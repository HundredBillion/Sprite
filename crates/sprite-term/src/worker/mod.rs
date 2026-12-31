//! The terminal-owner worker.
//!
//! One worker thread per Terminal Session owns the PTY master and every
//! libghostty value. Helper threads — the child waiter and the PTY pump —
//! report to it through the same ordered queue and never touch terminal state
//! themselves.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError};
use std::thread::JoinHandle;
use std::time::Instant;

use libghostty_vt::Terminal;
use libghostty_vt::key;
use portable_pty::{ExitStatus, MasterPty, PtySize};

use crate::pty::{self, Pump};
use crate::snapshot::Projector;
use crate::{
    ChildExit, Scroll, SelectionMode, SessionConfig, SessionError, SnapshotBundle, TerminalCommand,
    TerminalEvent, ValidTerminalSize,
};

pub(crate) mod closing;
pub(crate) use closing::finish_shutdown;
mod start;
use crate::hyperlink::resolve_hyperlink;
use crate::input::keys::{encode_focus, encode_key};
use crate::input::mouse::{
    PinnedAnchor, SelectionAnchor, WheelDestination, apply_selection, encode_mouse, encode_wheel,
    selection_text, track_selection_anchor, wheel_destination,
};
use crate::input::paste::encode_paste;
use start::{apply_color_defaults, apply_cursor_defaults};
use std::ops::ControlFlow::{self, Break as Stop, Continue};
type Flow = ControlFlow<()>;
/// The first refusal from the terminal's own reply callback, which cannot
/// return an error of its own.
type PtyWriteError = Rc<RefCell<Option<SessionError>>>;

/// How much already-queued work one pass of the worker takes before it
/// captures: sixteen messages, or sixteen KiB of output, whichever comes first.
/// A burst then costs one snapshot rather than one per chunk, and a capture is
/// still never postponed behind an unbounded queue.
///
/// The output bound is checked after a chunk is parsed, so a pass can parse
/// just under one more chunk beyond it: at most about 32 KiB in all.
const BATCH_MESSAGES: usize = 16;
const BATCH_OUTPUT_BYTES: usize = 16 * 1024;

/// What one pass has taken so far, measured against the bounds above.
#[derive(Default)]
struct Batch {
    messages: usize,
    output_bytes: usize,
}

impl Batch {
    fn admit(&mut self, message: &Message) {
        self.messages += 1;
        match message {
            Message::PtyOutput(chunk) => {
                self.output_bytes += chunk.as_bytes().len();
            }
            #[cfg(any(test, feature = "test-support"))]
            Message::TestVtOutput(bytes) => {
                self.output_bytes += bytes.len();
            }
            _ => {}
        }
    }

    fn is_full(&self) -> bool {
        self.messages >= BATCH_MESSAGES || self.output_bytes >= BATCH_OUTPUT_BYTES
    }
}

/// How the PTY pump stopped.
pub(crate) enum PumpOutcome {
    Canceled,
    Eof,
    ReadError(String),
    #[cfg(unix)]
    WriteError(String),
}

/// The session-ending failure a pump outcome carries, if it carries one.
fn pump_failure(outcome: PumpOutcome) -> Option<SessionError> {
    match outcome {
        PumpOutcome::ReadError(error) => Some(SessionError::new("pty_read", error)),
        #[cfg(unix)]
        PumpOutcome::WriteError(error) => Some(SessionError::new("pty_write", error)),
        PumpOutcome::Canceled | PumpOutcome::Eof => None,
    }
}

/// Messages the worker accepts. Helper-thread reports and output share the
/// inbox, so their order is defined; commands and history requests wait on a
/// separate control lane that the worker reads first.
pub(crate) enum Message {
    Command(TerminalCommand),
    HistoryRequest {
        ticket: crate::Ticket,
        lines: crate::HistoryLines,
        cancelled: Arc<AtomicBool>,
    },
    #[cfg(test)]
    HistoryGate {
        reached: std::sync::mpsc::Sender<usize>,
        resume: Receiver<()>,
    },
    /// One chunk of PTY output, carrying one output permit.
    PtyOutput(crate::pty::OutputChunk),
    /// Direct VT output injected by tests when a platform PTY filters a
    /// sequence (such as Kitty graphics APC under Windows inbox ConPTY).
    #[cfg(any(test, feature = "test-support"))]
    TestVtOutput(Vec<u8>),
    /// The consumer took a snapshot and is ready for the next one.
    CaptureRequested,
    /// A knock: something is waiting on the control lane. Carries nothing.
    Wake,
    PumpStopped(PumpOutcome),
    ChildExited(Result<ExitStatus, String>),
    Shutdown,
}

impl Message {
    /// The command a refused control message carried.
    pub(crate) fn into_command(self) -> TerminalCommand {
        match self {
            Self::Command(command) => command,
            Self::HistoryRequest { .. }
            | Self::PtyOutput(_)
            | Self::CaptureRequested
            | Self::Wake
            | Self::PumpStopped(_)
            | Self::ChildExited(_)
            | Self::Shutdown => unreachable!("only a command is offered through admit"),
            #[cfg(test)]
            Self::HistoryGate { .. } => unreachable!("only a command is offered through admit"),
            #[cfg(any(test, feature = "test-support"))]
            Self::TestVtOutput(_) => unreachable!("only a command is offered through admit"),
        }
    }
}

/// The live PTY side of a session, owned solely by the worker.
struct Started {
    master: Box<dyn MasterPty + Send>,
    /// Recorded at spawn so the session's Ordinary Session Jobs can still be reached after the child
    /// itself is gone and its own process id means nothing.
    process_group: Option<i32>,
    processes: Option<pty::SessionProcesses>,
    waiter: JoinHandle<()>,
}

// Fields drop in declaration order, including on early return or unwind.
// Projection scratch, both encoders and the selection anchor must be released
// before terminal state.
struct Owned {
    projector: Projector<'static>,
    encoder: key::Encoder<'static>,
    mouse_encoder: libghostty_vt::mouse::Encoder<'static>,
    /// The content the current selection gesture's press landed on, until the
    /// next gesture or `ClearSelection`.
    selection_anchor: Option<PinnedAnchor>,
    terminal: Terminal<'static, 'static>,
}

/// What the parser raised and the worker has not yet published.
///
/// A title, a working directory and the bell each keep only their latest
/// state until publication: a program that retitles itself on every prompt or
/// progress tick would otherwise spend the event budget on names nobody sees.
#[derive(Default)]
struct Notices {
    bell_pending: bool,
    title: Option<Option<String>>,
    working_directory: Option<Option<String>>,
    /// The program a Windows console was started for. ConPTY titles a new
    /// console with that program's path, and cmd.exe puts the path back after
    /// each command; neither is a title the program chose.
    #[cfg(windows)]
    console_program: Option<std::path::PathBuf>,
    /// Whether a title of the program's own is the latest one taken in.
    #[cfg(windows)]
    titled: bool,
    /// The latest title taken in, as `retitle` reports it. Snapshots carry
    /// this rather than the parser's, so they agree with the events.
    #[cfg(windows)]
    shown: Option<String>,
}

impl Notices {
    fn retitle(&mut self, title: Option<String>) {
        #[cfg(windows)]
        let title = {
            let title = title.filter(|title| !self.is_console_default(title));
            // The default is reported as no title, and a console that has
            // not been titled yet has no title to take back.
            if title.is_none() && !self.titled {
                return;
            }
            self.titled = title.is_some();
            self.shown.clone_from(&title);
            title
        };
        self.title = Some(title);
    }

    #[cfg(windows)]
    fn is_console_default(&self, title: &str) -> bool {
        let title = std::path::Path::new(title);
        let (Some(program), Some(name)) = (self.console_program.as_deref(), title.file_name())
        else {
            return false;
        };
        let Some(program_name) = program.file_name() else {
            return false;
        };
        let name = name.to_ascii_lowercase();
        let mut wanted = program_name.to_ascii_lowercase();
        // A program named without its extension still runs as an `.exe`.
        if program.extension().is_none() {
            wanted.push(".exe");
        }
        title.is_absolute() && name == wanted
    }

    fn take(&mut self) -> Vec<TerminalEvent> {
        let mut events = Vec::new();
        if let Some(title) = self.title.take() {
            events.push(TerminalEvent::TitleChanged(title));
        }
        if let Some(directory) = self.working_directory.take() {
            events.push(TerminalEvent::WorkingDirectoryChanged(directory));
        }
        if std::mem::take(&mut self.bell_pending) {
            events.push(TerminalEvent::Bell);
        }
        events
    }
}

fn register_bell(
    terminal: &mut Terminal<'static, 'static>,
    notices: Rc<RefCell<Notices>>,
) -> Result<(), libghostty_vt::Error> {
    terminal
        .on_bell(move |_terminal: &Terminal<'_, '_>| {
            notices.borrow_mut().bell_pending = true;
        })
        .map(|_| ())
}

fn register_title(
    terminal: &mut Terminal<'static, 'static>,
    notices: Rc<RefCell<Notices>>,
) -> Result<(), libghostty_vt::Error> {
    terminal
        .on_title_changed(move |terminal: &Terminal<'_, '_>| {
            notices
                .borrow_mut()
                .retitle(crate::reported(terminal.title()));
        })
        .map(|_| ())
}

fn register_pwd(
    terminal: &mut Terminal<'static, 'static>,
    notices: Rc<RefCell<Notices>>,
) -> Result<(), libghostty_vt::Error> {
    terminal
        .on_pwd_changed(move |terminal: &Terminal<'_, '_>| {
            notices.borrow_mut().working_directory = Some(crate::reported(terminal.pwd()));
        })
        .map(|_| ())
}

struct Pending {
    selection_only: bool,
    generation: u64,
    dirty: bool,
}

impl Pending {
    fn selection_changed(&mut self) {
        self.selection_only |= !self.dirty;
        self.generation += 1;
        self.dirty = true;
    }

    fn mutated(&mut self) {
        self.selection_only = false;
        self.generation += 1;
        self.dirty = true;
    }
}

struct Runtime {
    started: Started,
    pump: Option<Pump>,
    inbox: Receiver<Message>,
    /// Commands and history requests, read before the inbox so input never
    /// waits behind output.
    control: Receiver<Message>,
    events: Arc<crate::event_mailbox::Mailbox>,
    shutdown: Arc<AtomicBool>,
    /// Detached when the session closes, so its duplicate of the master
    /// closes with the worker's own.
    foreground: Arc<crate::ForegroundWatch>,
    exit_status: Option<Result<ExitStatus, String>>,
    pump_stopped: bool,
    fatal: Option<SessionError>,
}

struct Session {
    owned: Owned,
    runtime: Runtime,
    input: pty::InputQueue,
    commands: SyncSender<Message>,
    snapshots: async_channel::Sender<Arc<SnapshotBundle>>,
    write_error: PtyWriteError,
    focused: Rc<std::cell::Cell<bool>>,
    clipboard_pending: Rc<RefCell<Vec<String>>>,
    notices: Rc<RefCell<Notices>>,
    pending: Pending,
    size: ValidTerminalSize,
    has_selection: bool,
    #[cfg(test)]
    cadence_metrics: Option<Arc<cadence_tests::Metrics>>,
}

fn emit(events: &Arc<crate::event_mailbox::Mailbox>, event: TerminalEvent) -> Flow {
    if events.publish(vec![event]) {
        Continue(())
    } else {
        Stop(())
    }
}

// The arguments mirror what `spawn` creates; bundling the channel ends would
// hide which end each caller, tests included, holds.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run(
    config: SessionConfig,
    commands: SyncSender<Message>,
    inbox: Receiver<Message>,
    control: Receiver<Message>,
    events: Arc<crate::event_mailbox::Mailbox>,
    snapshots: async_channel::Sender<Arc<SnapshotBundle>>,
    shutdown: Arc<AtomicBool>,
    foreground: Arc<crate::ForegroundWatch>,
) -> Option<pty::SessionProcesses> {
    let _completion = events.completion_guard();
    let started = match start::start(&config, &commands, Arc::clone(&events)) {
        Ok(started) => started,
        Err(error) => {
            events.seal(vec![TerminalEvent::Error(error)]);
            return None;
        }
    };
    // `start` spawned the child on this thread, so this is the name it had
    // before exec.
    foreground.attach_session(
        &*started.master,
        started.processes.as_ref(),
        started.process_group,
        pty::spawner_name(),
    );
    let mut runtime = Runtime {
        started,
        pump: None,
        inbox,
        control,
        events,
        shutdown,
        foreground,
        exit_status: None,
        pump_stopped: true,
        fatal: None,
    };
    let pump = match Pump::start_master(&*runtime.started.master, commands.clone()) {
        Ok(pump) => pump,
        Err(error) => {
            runtime.fatal = Some(error);
            return closing::close(runtime);
        }
    };
    let input = pump.input();
    runtime.pump = Some(pump);
    runtime.pump_stopped = false;
    let initialized = match start::initialize(&config, &input) {
        Ok(initialized) => initialized,
        Err(error) => {
            runtime.fatal = Some(error);
            return closing::close(runtime);
        }
    };
    let start::Initialized {
        owned,
        write_error,
        focused,
        clipboard_pending,
        notices,
    } = initialized;
    let mut session = Session {
        owned,
        runtime,
        input,
        commands,
        snapshots,
        write_error,
        focused,
        clipboard_pending,
        notices,
        pending: Pending {
            selection_only: false,
            generation: 0,
            dirty: true,
        },
        size: config.size,
        has_selection: false,
        #[cfg(test)]
        cadence_metrics: cadence_tests::metrics_for(&config),
    };
    if emit(&session.runtime.events, TerminalEvent::Ready).is_continue()
        && session.capture().is_continue()
    {
        while !session.runtime.shutdown.load(Ordering::SeqCst) {
            // The drain deadline comes before the control lane, so a lane
            // that never empties cannot hold the worker past it.
            let remaining = session.runtime.events.drain_remaining();
            if remaining.is_some_and(|remaining| remaining.is_zero()) {
                break;
            }
            // Input first: a command never waits behind output.
            let message = match session.runtime.control.try_recv() {
                Ok(message) => Some(message),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => match remaining {
                    Some(remaining) => session.runtime.inbox.recv_timeout(remaining).ok(),
                    None => session.runtime.inbox.recv().ok(),
                },
            };
            let Some(message) = message else { break };
            if session.handle(message).is_break() {
                break;
            }
        }
    }
    session.finish()
}

impl Session {
    /// Handles one message, then whatever was already queued behind it, and
    /// captures once for the whole pass.
    ///
    /// A pass takes only what is already waiting — it never waits for more —
    /// and stops at `BATCH_MESSAGES` messages or `BATCH_OUTPUT_BYTES` of output.
    fn handle(&mut self, first: Message) -> Flow {
        let mut batch = Batch::default();
        let mut next = Some(first);
        while let Some(message) = next.take() {
            batch.admit(&message);
            // What earlier output in this pass raised is published before
            // anything else is handled, so a command's own event never
            // overtakes the notices that preceded it.
            let is_output = matches!(message, Message::PtyOutput(_));
            #[cfg(any(test, feature = "test-support"))]
            let is_output = is_output || matches!(message, Message::TestVtOutput(_));
            if !is_output && self.publish_notices().is_break() {
                // Nothing more is delivered, but a helper's report already
                // taken from the queue is still recorded: each helper reports
                // once, and closing waits for both reports.
                if matches!(message, Message::PumpStopped(_) | Message::ChildExited(_)) {
                    // The loop is stopping already, so whether recording the
                    // report would have stopped it changes nothing.
                    match self.apply(message) {
                        Continue(()) | Stop(()) => {}
                    }
                }
                return Stop(());
            }
            self.apply(message)?;
            if batch.is_full() || self.runtime.shutdown.load(Ordering::SeqCst) {
                break;
            }
            // Control first, then whatever output is already waiting. A
            // control message counts against the batch like any other.
            next = self
                .runtime
                .control
                .try_recv()
                .ok()
                .or_else(|| self.runtime.inbox.try_recv().ok());
        }
        self.publish_notices()?;
        self.capture()
    }

    /// Publishes, as one batch, everything parsing has raised since the last
    /// publication: the first refused reply, the latest title and working
    /// directory, at most one bell, and every accepted clipboard write.
    fn publish_notices(&mut self) -> Flow {
        let mut batch = Vec::new();
        if let Some(error) = self.write_error.borrow_mut().take() {
            batch.push(TerminalEvent::Error(error));
        }
        batch.extend(self.notices.borrow_mut().take());
        batch.extend(
            self.clipboard_pending
                .borrow_mut()
                .drain(..)
                .map(TerminalEvent::ClipboardWrite),
        );
        // Nothing to say is not a publication: the mailbox lock and the
        // receiver's wake are spent only on something to deliver.
        if batch.is_empty() {
            return Continue(());
        }
        if self.runtime.events.publish(batch) {
            Continue(())
        } else {
            Stop(())
        }
    }

    /// Applies one message to the terminal. Capturing is the pass's business.
    fn apply(&mut self, message: Message) -> Flow {
        let message = match message {
            Message::HistoryRequest {
                ticket,
                lines,
                cancelled,
            } => {
                if cancelled.load(Ordering::SeqCst) {
                    return Continue(());
                }
                Message::Command(TerminalCommand::CaptureHistory { ticket, lines })
            }
            other @ (Message::Command(_)
            | Message::PtyOutput(_)
            | Message::CaptureRequested
            | Message::Wake
            | Message::PumpStopped(_)
            | Message::ChildExited(_)
            | Message::Shutdown) => other,
            #[cfg(test)]
            other @ Message::HistoryGate { .. } => other,
            #[cfg(any(test, feature = "test-support"))]
            other @ Message::TestVtOutput(_) => other,
        };
        let Self {
            owned:
                Owned {
                    projector,
                    encoder,
                    mouse_encoder,
                    selection_anchor,
                    terminal,
                },
            runtime:
                Runtime {
                    started: Started { master, .. },
                    events,
                    foreground,
                    exit_status,
                    pump_stopped,
                    fatal,
                    ..
                },
            input,
            commands,
            focused,
            pending,
            size,
            has_selection,
            #[cfg(windows)]
            notices,
            ..
        } = self;
        match message {
            Message::HistoryRequest { .. } => {
                unreachable!("history request normalized before dispatch")
            }
            #[cfg(test)]
            Message::HistoryGate { reached, resume } => {
                reached.send(HISTORY_TRAVERSALS.get()).ok();
                resume.recv_timeout(std::time::Duration::from_secs(10)).ok();
            }
            Message::PtyOutput(chunk) => {
                // One chunk, one mutation, one generation. What the parser
                // raised on the way is published when the pass ends.
                terminal.vt_write(chunk.as_bytes());
                #[cfg(test)]
                if let Some(metrics) = &self.cadence_metrics {
                    metrics.parsed(chunk.as_bytes().len());
                }
                pending.mutated();
                drop(chunk);
            }
            #[cfg(any(test, feature = "test-support"))]
            Message::TestVtOutput(bytes) => {
                terminal.vt_write(&bytes);
                #[cfg(test)]
                if let Some(metrics) = &self.cadence_metrics {
                    metrics.parsed(bytes.len());
                }
                pending.mutated();
            }
            // Not a no-op: a wake. The snapshot slot holds one bundle
            // (SNAPSHOT_CAPACITY = 1), so a mutation arriving while it is full
            // leaves `dirty` set with the loop blocked on `recv`. This gives
            // the gate below a second pass once the app has drained the slot.
            Message::CaptureRequested | Message::Wake => {}
            Message::Command(command) => match command {
                TerminalCommand::Input(bytes) => {
                    // Trusted, already-encoded bytes: one command, one write.
                    // Raw input is a transport, not a keystroke, so it does not
                    // move a reader who is looking at history.
                    if let Err(error) = input.write(bytes) {
                        emit(events, TerminalEvent::Error(error))?;
                    }
                }
                TerminalCommand::Key(event) => {
                    // Typing returns the Pane to live output, so the result of
                    // the keystroke is visible rather than scrolled off above.
                    if return_to_bottom(terminal) {
                        pending.mutated();
                    }
                    match encode_key(encoder, terminal, &event) {
                        Ok(bytes) => {
                            if let Err(error) = input.write(bytes) {
                                emit(events, TerminalEvent::Error(error))?;
                            }
                        }
                        // An unencodable key is reported but does not end the
                        // session; the next keystroke may well work.
                        Err(error) => {
                            emit(events, TerminalEvent::Error(error))?;
                        }
                    }
                }
                TerminalCommand::Resize(requested) => {
                    match apply_resize(master.as_ref(), terminal, requested) {
                        Ok(()) => {
                            // Published only once both backends agree, so the
                            // application never sees a size one of them refused.
                            *size = requested;
                            pending.mutated();
                        }
                        // The two external mutations cannot be rolled back
                        // together, so an uncertain pair is never presented as
                        // coherent: keep the last published size and close.
                        Err(error) => {
                            *fatal = Some(error);
                            return Stop(());
                        }
                    }
                }
                TerminalCommand::Scroll(scroll) => {
                    // Moving the viewport changes what is visible, so it is a
                    // terminal mutation like any other and earns a generation.
                    terminal.scroll_viewport(match scroll {
                        Scroll::Top => libghostty_vt::terminal::ScrollViewport::Top,
                        Scroll::Bottom => libghostty_vt::terminal::ScrollViewport::Bottom,
                        Scroll::Delta(rows) => {
                            libghostty_vt::terminal::ScrollViewport::Delta(rows as isize)
                        }
                    });
                    pending.mutated();
                }
                TerminalCommand::ScrollAndSelect {
                    rows,
                    anchor,
                    head,
                    token,
                } => {
                    if token.is_cancelled() {
                        return Continue(());
                    }
                    terminal.scroll_viewport(libghostty_vt::terminal::ScrollViewport::Delta(
                        rows as isize,
                    ));
                    let anchor = match selection_anchor.as_ref() {
                        Some(tracked) => SelectionAnchor::Tracked(tracked),
                        None => SelectionAnchor::Cell(anchor),
                    };
                    match apply_selection(terminal, anchor, head, SelectionMode::Character, false) {
                        Ok(installed) => *has_selection = installed,
                        Err(error) => emit(events, TerminalEvent::Error(error))?,
                    }
                    pending.mutated();
                }
                TerminalCommand::Wheel(event) => {
                    // Where a wheel turn goes depends on terminal state the
                    // application cannot see, so the decision is made here for
                    // the same reason a click's is.
                    match wheel_destination(terminal, &event) {
                        Ok(WheelDestination::Child(kind)) => {
                            match encode_wheel(
                                kind,
                                mouse_encoder,
                                encoder,
                                terminal,
                                &event,
                                *size,
                            ) {
                                Ok(bytes) => {
                                    if let Err(error) = input.write(bytes) {
                                        emit(events, TerminalEvent::Error(error))?;
                                    }
                                }
                                Err(error) => {
                                    emit(events, TerminalEvent::Error(error))?;
                                }
                            }
                        }
                        Ok(WheelDestination::Viewport) => {
                            terminal.scroll_viewport(
                                libghostty_vt::terminal::ScrollViewport::Delta(event.rows as isize),
                            );
                            pending.mutated();
                        }
                        Err(error) => {
                            emit(events, TerminalEvent::Error(error))?;
                        }
                    }
                }
                TerminalCommand::BeginSelection { anchor } => {
                    // A new gesture: what was selected goes, and the press is
                    // pinned to the content under it before later output can
                    // move that content out from under the pointer.
                    *selection_anchor = None;
                    *has_selection = false;
                    if let Err(error) = terminal
                        .set_selection(None)
                        .map_err(|error| SessionError::new("clear_selection", error))
                    {
                        emit(events, TerminalEvent::Error(error))?;
                    }
                    match track_selection_anchor(terminal, anchor) {
                        Ok(tracked) => *selection_anchor = Some(tracked),
                        // Reported; the gesture then extends from the cells its
                        // `Select`s name, as a selection without a press does.
                        Err(error) => emit(events, TerminalEvent::Error(error))?,
                    }
                    pending.selection_changed();
                }
                TerminalCommand::Select {
                    anchor,
                    head,
                    mode,
                    rectangle,
                } => {
                    let anchor = match selection_anchor.as_ref() {
                        Some(tracked) => SelectionAnchor::Tracked(tracked),
                        None => SelectionAnchor::Cell(anchor),
                    };
                    match apply_selection(terminal, anchor, head, mode, rectangle) {
                        // `false`: the anchored content is gone (evicted, or
                        // its row rotated away) or the other screen is showing,
                        // and the selection was cleared rather than moved.
                        Ok(installed) => {
                            *has_selection = installed;
                            pending.selection_changed();
                        }
                        // A selection that cannot be resolved is reported, but
                        // it does not end the session: the next gesture may
                        // well land somewhere valid.
                        Err(error) => {
                            emit(events, TerminalEvent::Error(error))?;
                        }
                    }
                }
                TerminalCommand::ClearSelection => {
                    *selection_anchor = None;
                    *has_selection = false;
                    if let Err(error) = terminal
                        .set_selection(None)
                        .map_err(|error| SessionError::new("clear_selection", error))
                    {
                        emit(events, TerminalEvent::Error(error))?;
                    }
                    pending.selection_changed();
                }
                TerminalCommand::CopySelection => {
                    let event = match selection_text(terminal) {
                        Ok(text) => TerminalEvent::SelectionCopied(text),
                        Err(error) => TerminalEvent::Error(error),
                    };
                    emit(events, event)?;
                }
                TerminalCommand::Mouse(event) => {
                    // Routed here, never in the application: the terminal owns
                    // the reporting mode, so it is the only place that can
                    // decide without the two sides disagreeing.
                    match encode_mouse(mouse_encoder, terminal, &event, *size) {
                        Ok(Some(bytes)) => {
                            if let Err(error) = input.write(bytes) {
                                emit(events, TerminalEvent::Error(error))?;
                            }
                        }
                        // Withheld: the child is not reporting, or the override
                        // modifier claimed it for Sprite's own selection.
                        Ok(None) => {}
                        Err(error) => {
                            emit(events, TerminalEvent::Error(error))?;
                        }
                    }
                }
                TerminalCommand::Paste(text) => {
                    match encode_paste(terminal, &text) {
                        // Queued whole; the pump feeds it to the PTY as the
                        // PTY has room, so its size costs the pane nothing.
                        Ok(bytes) => {
                            if return_to_bottom(terminal) {
                                pending.mutated();
                            }
                            if let Err(error) = input.write(bytes) {
                                emit(events, TerminalEvent::Error(error))?;
                            }
                        }
                        Err(error) => {
                            emit(events, TerminalEvent::Error(error))?;
                        }
                    }
                }
                TerminalCommand::CommitText(text) => {
                    // Typing, so it returns the reader to where the result will
                    // appear, exactly as a keystroke does.
                    if return_to_bottom(terminal) {
                        pending.mutated();
                    }
                    if let Err(error) = input.write(text.into_bytes()) {
                        emit(events, TerminalEvent::Error(error))?;
                    }
                }
                TerminalCommand::Focus(gained) => {
                    focused.set(gained);
                    match encode_focus(terminal, gained) {
                        Ok(Some(bytes)) => {
                            if let Err(error) = input.write(bytes) {
                                emit(events, TerminalEvent::Error(error))?;
                            }
                        }
                        // The child never asked for focus reports.
                        Ok(None) => {}
                        Err(error) => {
                            emit(events, TerminalEvent::Error(error))?;
                        }
                    }
                }
                TerminalCommand::ResolveHyperlink {
                    position,
                    request_id,
                } => {
                    let frame = if pending.dirty {
                        None
                    } else {
                        projector.current_render(pending.generation)
                    };
                    let resolved = resolve_hyperlink(terminal, position, frame);
                    emit(
                        events,
                        TerminalEvent::Hyperlink {
                            position,
                            request_id,
                            generation: pending.generation,
                            span: resolved.as_ref().map(|link| link.span),
                            uri: resolved.map(|link| link.uri),
                        },
                    )?;
                }
                TerminalCommand::Capture => pending.dirty = true,
                TerminalCommand::SetColors(colors) => {
                    // Applied on this thread, against this pane's own terminal,
                    // so a reload cannot interleave with the parser.
                    if let Err(error) = apply_color_defaults(terminal, &colors) {
                        emit(events, TerminalEvent::Error(error))?;
                    }
                    // The colours live in the render state, so a frame has to be
                    // taken for anyone to see them.
                    pending.mutated();
                    commands.try_send(Message::CaptureRequested).ok();
                }
                TerminalCommand::SetCursor(cursor) => {
                    if let Err(error) = apply_cursor_defaults(terminal, cursor) {
                        emit(events, TerminalEvent::Error(error))?;
                    }
                    pending.mutated();
                    commands.try_send(Message::CaptureRequested).ok();
                }
                TerminalCommand::CaptureGraphics => match projector.capture_graphics(terminal) {
                    Ok(snapshot) => {
                        emit(events, TerminalEvent::Graphics(snapshot))?;
                    }
                    Err(error) => {
                        emit(events, TerminalEvent::Error(error))?;
                    }
                },
                TerminalCommand::CaptureHistory { ticket, lines } => {
                    // Answered once, from this thread, against the same
                    // terminal the snapshots come from — so the rows returned
                    // belong to one generation rather than a moving target.
                    // Both outcomes carry the ticket, so the answer can only
                    // reach the request that asked.
                    #[cfg(test)]
                    HISTORY_TRAVERSALS.set(HISTORY_TRAVERSALS.get() + 1);
                    let foreground = foreground_executable(master.as_ref(), foreground.as_ref());
                    #[cfg(windows)]
                    projector.shown_title.clone_from(&notices.borrow().shown);
                    match projector.capture_history(
                        pending.generation,
                        *size,
                        lines.get(),
                        foreground,
                        terminal,
                    ) {
                        Ok(history) => {
                            emit(
                                events,
                                TerminalEvent::History {
                                    ticket,
                                    snapshot: Arc::new(history),
                                },
                            )?;
                        }
                        Err(error) => {
                            emit(events, TerminalEvent::HistoryFailed { ticket, error })?;
                        }
                    }
                }
            },
            Message::ChildExited(status) => {
                // Recorded, not published: Exited is only sent once Ordinary Session Job
                // cleanup has finished, so its signal is never presented as an
                // unexpected failure.
                *exit_status = Some(status);
                if *pump_stopped {
                    return Stop(());
                }
                return Continue(());
            }
            Message::PumpStopped(outcome) => {
                if let Some(error) = pump_failure(outcome) {
                    fatal.get_or_insert(error);
                }
                *pump_stopped = true;
                // End of output usually means the child is already gone and its
                // waiter is about to say so. Closing here would race that report
                // and swallow the exit status, so the loop stays open for it;
                // shutdown and a dropped session still end it immediately.
                if exit_status.is_some() {
                    return Stop(());
                }
                return Continue(());
            }
            Message::Shutdown => return Stop(()),
        }

        Continue(())
    }

    fn capture(&mut self) -> Flow {
        // The final snapshot suffices after exit; intermediate projections spend the drain budget.
        if self.runtime.events.drain_remaining().is_some() {
            return Continue(());
        }
        if self.pending.dirty && self.snapshots.is_empty() {
            let capture = {
                #[cfg(test)]
                let _capture = self
                    .cadence_metrics
                    .as_ref()
                    .map(|metrics| metrics.capture(false));
                #[cfg(windows)]
                self.owned
                    .projector
                    .shown_title
                    .clone_from(&self.notices.borrow().shown);
                self.owned.projector.capture(
                    self.pending.generation,
                    self.size,
                    self.has_selection,
                    self.pending.selection_only,
                    &self.owned.terminal,
                )
            };
            self.pending.selection_only = false;
            self.pending.dirty = match capture {
                Ok(bundle) => self.snapshots.try_send(Arc::new(bundle)).is_err(),
                Err(error) => {
                    emit(&self.runtime.events, TerminalEvent::Error(error))?;
                    true
                }
            };
        }
        Continue(())
    }

    fn drain_accepted_output(&mut self) {
        if self.runtime.events.drain_remaining().is_none() || !self.runtime.events.producer_ready()
        {
            return;
        }
        if self.runtime.shutdown.load(Ordering::SeqCst) {
            return;
        }
        if let Some(pump) = &self.runtime.pump {
            pump.cancel();
        }
        // Cancel new reads, then parse the bounded output already accepted by the pump.
        let deadline = Instant::now() + self.runtime.events.finish_remaining().unwrap_or_default();
        while !self.runtime.pump_stopped && !self.runtime.shutdown.load(Ordering::SeqCst) {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let Ok(message) = self.runtime.inbox.recv_timeout(remaining) else {
                break;
            };
            // One message at a time and published as it goes: this drain must
            // not apply commands the way a pass would.
            if matches!(
                message,
                Message::PtyOutput(_) | Message::PumpStopped(_) | Message::ChildExited(_)
            ) && (self.apply(message).is_break() || self.publish_notices().is_break())
            {
                break;
            }
        }
    }

    fn finish(mut self) -> Option<pty::SessionProcesses> {
        self.drain_accepted_output();
        if self.pending.dirty
            && let Ok(bundle) = {
                #[cfg(test)]
                let _capture = self
                    .cadence_metrics
                    .as_ref()
                    .map(|metrics| metrics.capture(true));
                #[cfg(windows)]
                self.owned
                    .projector
                    .shown_title
                    .clone_from(&self.notices.borrow().shown);
                self.owned.projector.capture(
                    self.pending.generation,
                    self.size,
                    self.has_selection,
                    self.pending.selection_only,
                    &self.owned.terminal,
                )
            }
        {
            self.snapshots.force_send(Arc::new(bundle)).ok();
        }
        drop(self.owned);
        closing::close(self.runtime)
    }
}

/// The basename of the program in the foreground of this terminal.
///
/// Read from the process the kernel already reports as the terminal's
/// foreground group leader, and only its name — see `pty::process_name`
/// for what is deliberately not read, and why an unavailable name is `None`
/// rather than a guess.
fn foreground_executable(
    master: &(dyn MasterPty + Send),
    foreground: &crate::ForegroundWatch,
) -> Option<String> {
    #[cfg(unix)]
    {
        let _ = foreground;
        let leader = master.process_group_leader()?;
        pty::process_name(leader)
    }
    #[cfg(windows)]
    {
        let _ = master;
        foreground.state().program().map(str::to_owned)
    }
}

/// Pins the viewport to live output. Returns whether it actually moved, so an
/// already-live Pane does not spend a generation on nothing.
fn return_to_bottom(terminal: &mut Terminal<'_, '_>) -> bool {
    let Ok(scrollbar) = terminal.scrollbar() else {
        return false;
    };
    if scrollbar.offset.saturating_add(scrollbar.len) >= scrollbar.total {
        return false;
    }
    terminal.scroll_viewport(libghostty_vt::terminal::ScrollViewport::Bottom);
    true
}

/// Applies one resize to both backends in a fixed order.
///
/// The kernel is told the total pixel size it reports to the child, while
/// libghostty is given the per-cell metrics it uses for image protocols and
/// size reports; the two are different numbers describing the same window.
///
/// ConPTY knows only rows and columns, and answers every resize by drawing the
/// whole screen again, so a change of cell size alone is not passed on to it.
fn apply_resize(
    master: &(dyn MasterPty + Send),
    terminal: &mut Terminal<'_, '_>,
    size: ValidTerminalSize,
) -> Result<(), SessionError> {
    let already_sized = cfg!(windows)
        && master
            .get_size()
            .is_ok_and(|now| (now.rows, now.cols) == (size.rows(), size.cols()));
    if !already_sized {
        master
            .resize(PtySize {
                rows: size.rows(),
                cols: size.cols(),
                pixel_width: size.pixel_width(),
                pixel_height: size.pixel_height(),
            })
            .map_err(|error| SessionError::new("resize_pty", error))?;
    }

    terminal
        .resize(
            size.cols(),
            size.rows(),
            size.cell_width_px(),
            size.cell_height_px(),
        )
        .map_err(|error| SessionError::new("resize_terminal", error))
}

#[cfg(test)]
mod bell_tests {
    use super::*;

    #[test]
    fn one_bell_per_chunk_and_no_bell_for_the_next_silent_chunk() {
        let mut terminal = crate::new_terminal(80, 24, 0).expect("terminal");
        let notices = Rc::new(RefCell::new(Notices::default()));
        register_bell(&mut terminal, Rc::clone(&notices)).expect("bell callback");

        terminal.vt_write(&vec![7; 16 * 1024]);
        assert!(matches!(
            notices.borrow_mut().take().as_slice(),
            [TerminalEvent::Bell]
        ));
        terminal.vt_write(b"next snapshot");
        assert!(notices.borrow_mut().take().is_empty());
        terminal.vt_write(b"\x07");
        assert!(matches!(
            notices.borrow_mut().take().as_slice(),
            [TerminalEvent::Bell]
        ));
    }
}

#[cfg(test)]
mod closing_regressions {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn closed_ready_consumer_drains_a_full_worker_queue_before_join() {
        const CHILD: &str = "SPRITE_READY_CLOSE_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let (commands, inbox) = std::sync::mpsc::sync_channel(1);
            let (_control, control_rx) = std::sync::mpsc::sync_channel(1);
            commands.send(Message::CaptureRequested).unwrap();
            let (events, receiver) = crate::event_mailbox::bounded(1);
            drop(receiver);
            let (snapshots, _receiver) = async_channel::bounded(1);
            let exe = crate::test_child_support::ensure_test_child_exe().unwrap();
            run(
                SessionConfig::command(exe.as_os_str(), vec!["--exit".into(), "0".into()]),
                commands,
                inbox,
                control_rx,
                events,
                snapshots,
                Arc::new(AtomicBool::new(true)),
                Arc::new(crate::ForegroundWatch::default()),
            );
            return;
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "worker::closing_regressions::closed_ready_consumer_drains_a_full_worker_queue_before_join", "--nocapture"])
            .env(CHILD, "1")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                let output = child.wait_with_output().unwrap();
                assert!(
                    String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                    "shutdown subprocess must run its exact test"
                );
                break;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("worker joined the pump while its report was blocked by a full queue");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod notice_tests;

#[cfg(test)]
mod coalescing_tests;

#[cfg(test)]
thread_local! {
    static HISTORY_TRAVERSALS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod cadence_tests;

#[cfg(test)]
mod pending_tests {
    use super::Pending;
    #[test]
    fn output_and_selection_in_either_order_require_content_refresh() {
        let mut pending = Pending {
            dirty: false,
            generation: 0,
            selection_only: false,
        };
        pending.selection_changed();
        pending.selection_changed();
        assert!(pending.selection_only);
        pending.mutated();
        assert!(!pending.selection_only);
        pending.selection_changed();
        assert!(!pending.selection_only);
    }
}
