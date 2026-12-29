//! One window: ordered tabs, each holding a tree of panes.
//!
//! The workspace owns the tabs, positions the active tab's panes in their share
//! of the window, and routes focus. It creates a session per pane and never
//! shares one, which is the property `Tabs` and `PaneTree` pin without
//! needing a window.

mod divider;
mod keymap;
use divider::*;
mod close_gate;
use close_gate::*;
mod quit_gesture;
use quit_gesture::{QuitGesture, QuitSource};
mod tab_strip;
use tab_strip::*;
mod reload;
use reload::*;
mod pane_factory;
use pane_factory::*;
mod clock;
mod control;
mod lane_drain;
mod surface_routing;
use control::ControlState;
#[cfg(test)]
mod control_tests;
#[cfg(test)]
pub(crate) mod test_support;
pub(crate) use reload::{Patience, RelayError, Relayed, ReloadRequest, relay};

use sprite_pane::PaneHandle;
use sprite_ui::prelude::*;
use sprite_ui::{
    Context, CursorStyle, FocusHandle, Focusable, KeyDownEvent, Pixels, SharedString, Size, Window,
    div, px, rgb,
};

use std::rc::Rc;
use std::sync::Arc;

use crate::control::ConfigVerb;
use crate::observation::panes::{PaneLink, Placement, WindowPanes};
use crate::pane_tree::{Direction, Orientation, PaneId};
use crate::surface::Refusal;
use crate::surface::channel::{SurfaceEndpoint, SurfaceRequest};
use crate::tabs::{TabId, Tabs};
use crate::terminal_view::{PaneExit, TerminalView};
use crate::tokens::TokenRegistry;

#[cfg(test)]
thread_local! {
    static DISPLAY_STRINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn display_text(text: String) -> SharedString {
    #[cfg(test)]
    DISPLAY_STRINGS.with(|count| count.set(count.get() + 1));
    text.into()
}

const BACKGROUND: u32 = 0x101014;
/// Drawn between panes so a split is visible without a separate widget.
const DIVIDER: u32 = 0x2a2a34;
const DIVIDER_PX: f32 = 1.0;
/// How wide a divider's grab area is. One pixel cannot be hit with a mouse, so
/// the strip is wider than the line it moves.
const DIVIDER_GRAB_PX: f32 = 7.0;
/// The narrowest either side of a dragged split may become.
///
/// Roughly fifteen columns or six rows at the default font size. It holds the
/// side, not the panes nested inside it: a side that is itself split shares
/// this width among its own panes. A split under four floors uses a quarter of
/// itself instead, so a small split can still be moved.
const DIVIDER_FLOOR_PX: f32 = 120.0;
/// How far one keyboard nudge moves a boundary.
const DIVIDER_NUDGE_PX: f32 = 20.0;
/// The divider under the pointer, or being dragged.
const DIVIDER_HOVER: u32 = 0x6a6a80;
const TAB_STRIP_HEIGHT: f32 = 28.0;
const TAB_ACTIVE_BG: u32 = 0x1d1d24;
/// A tab whose name is being typed, so the edit is visibly somewhere.
const TAB_EDIT_BG: u32 = 0x2a2a3a;
const TAB_INACTIVE_FG: u32 = 0x8a8a99;
const TAB_ACTIVE_FG: u32 = 0xe6e6ef;

pub struct Workspace {
    tabs: Tabs<Rc<dyn PaneHandle<Request = SurfaceRequest>>>,
    /// The panes Pane Control reads. Shared with the socket's serving
    /// threads, and the only route from a read to a pane.
    panes: Arc<WindowPanes>,
    focus: FocusHandle,
    /// What the configuration file says, and nothing else.
    ///
    /// Font zoom is kept beside it in `font_zoom` rather than written into it,
    /// so a reload compares the file with the file: zooming is not a
    /// configuration change, and a reload that only recoloured the window
    /// neither undoes the zoom nor reports a font change. What panes run with
    /// is `active_settings`.
    settings: crate::config::Settings,
    /// Whether `--low-memory` was passed on the command line, preserved across
    /// `config reload` even if the file omits `profile = "compact"`.
    low_memory: bool,
    /// The size font zoom chose, while it differs from the file's.
    ///
    /// `None` follows the file's size. Reset clears it, which returns to what
    /// a person configured rather than to Sprite's own default.
    font_zoom: Option<crate::config::FontSize>,
    /// What every pane in this window runs instead of a login shell.
    ///
    /// Held so that a pane created later — by a split or a new tab — runs the
    /// same thing the window was asked to run.
    command: Option<Vec<std::ffi::OsString>>,
    mode: Mode,
    quit_gesture: QuitGesture,
    quit_timer: Option<sprite_ui::Task<()>>,
    quit_key_claimed: bool,
    pending_cleanups: Vec<PendingCleanup>,
    /// When resources were last sampled, and how many panes there were then.
    resources_sampled: Option<(std::time::Instant, usize)>,
    stopping: bool,
    /// The platform's Quit Request this window answers when its pane cleanup
    /// finishes: a Quit from the Dock or the menu bar, or the session ending.
    quit_request: Option<sprite_ui::TerminateReply>,
    #[cfg(test)]
    cleanup_gates: std::collections::VecDeque<async_channel::Receiver<()>>,
    /// Each pane cleanup thread, in the order it started, so a test can wait
    /// for one to finish before it runs the executor.
    #[cfg(test)]
    cleanup_threads: Vec<Option<std::thread::JoinHandle<()>>>,
    /// The file this window was told to read, if it was told.
    ///
    /// Kept so a reload re-reads *that* file rather than quietly switching to
    /// the one discovery would have found: a window started with `--config`
    /// must not change which file it obeys halfway through its life.
    config_path: Option<std::path::PathBuf>,
    /// Keeps the reload listener alive for as long as the window is.
    _reload: sprite_ui::Task<()>,
    #[cfg(test)]
    reload_sender: async_channel::Sender<ReloadRequest>,
    /// The Surface Channel, if the window could open one.
    surfaces: Option<SurfaceEndpoint>,
    /// Keeps the surface request loop alive for as long as the window is.
    _surface_requests: [sprite_ui::Task<()>; 2],
    /// Ordinary shell exits are handled here, where the owning tab is known.
    exit_sender: async_channel::Sender<(TabId, PaneId)>,
    _exits: sprite_ui::Task<()>,
    /// What the title bar currently says, so it is set only when it changes:
    /// the platform call is not free, and render runs every frame.
    window_title: Option<SharedString>,
    wanted_title: SharedString,
    pane_titles: std::collections::HashMap<sprite_ui::EntityId, PaneTitle>,
    labels: Vec<(TabId, SharedString)>,
    viewport: Size<Pixels>,
    placements: Vec<PanePlacement>,
    dividers: Vec<(DividerPlacement, SharedString)>,
    published: Vec<(PaneId, Placement)>,
    _bounds: sprite_ui::Subscription,
    /// Withdraws a close question when the window stops being the active one.
    _activation: sprite_ui::Subscription,
    /// The window's one clock: blink phase and title discovery for every pane.
    _clock: sprite_ui::Task<()>,
    control: ControlState,
    #[cfg(test)]
    control_sender: async_channel::Sender<crate::control::Message>,
    _control_task: sprite_ui::Task<()>,
}

struct PaneTitle {
    title: Option<SharedString>,
    _subscription: sprite_ui::Subscription,
}

enum Mode {
    Idle,
    Renaming(TabRename),
    DraggingDivider(DividerDrag),
}

impl Mode {
    fn renaming(&self) -> Option<&TabRename> {
        if let Self::Renaming(rename) = self {
            Some(rename)
        } else {
            None
        }
    }

    fn divider_drag(&self) -> Option<DividerDrag> {
        if let Self::DraggingDivider(drag) = self {
            Some(*drag)
        } else {
            None
        }
    }
}

impl Workspace {
    pub fn init_compact_runtime() {
        crate::picture::init_vram_budget(crate::config::Settings::COMPACT_VRAM_BUDGET_BYTES);
        crate::surface::svg_decode::set_skip_system_fonts(true);
    }

    pub fn new(
        command: Option<Vec<std::ffi::OsString>>,
        settings: crate::config::Settings,
        config_path: Option<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_low_memory(command, settings, config_path, false, window, cx)
    }

    pub fn new_with_low_memory(
        command: Option<Vec<std::ffi::OsString>>,
        mut settings: crate::config::Settings,
        config_path: Option<std::path::PathBuf>,
        low_memory: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if low_memory {
            settings.apply_low_memory();
        }
        // Opened before the first session, so every session this window
        // launches — including the first — is told the key and its own pane.
        let panes = WindowPanes::new();
        let (control_sender, control_receiver) =
            async_channel::bounded(crate::control::MAX_CONNECTIONS);
        // The socket's threads are not the GPUI thread, and a reload has to
        // touch views. So a request crosses back on a channel and is answered
        // from here, with the socket thread waiting on a reply of its own.
        let (reload_tx, reload_rx) = reload_channel();
        // Opened before the first session, so every session this window
        // launches — including the first — can be reached.
        let mut control = ControlState::new();
        control.open(crate::control::Lanes {
            control: control_sender.clone(),
            reload: reload_tx.clone(),
            panes: Arc::clone(&panes),
        });

        let (surface_lanes, surface_receivers) = crate::surface::lanes::surface_lanes();
        let surface_key = crate::local_socket::SocketKey::generate()
            .inspect_err(|error| { tracing::warn!(target: "sprite_app::surface", kind = ?error.kind(), "surface key generation failed"); })
            .ok()
            .map(Arc::new);
        let surfaces = surface_key.and_then(|key| SurfaceEndpoint::open(control.window().to_owned(), key, surface_lanes).inspect_err(|error| { tracing::warn!(target: "sprite_app::surface", kind = ?error.kind(), "surface endpoint failed"); }).ok());

        // Published before the settings, so a pane rendering on the first
        // settings notification already finds its colours by name.
        cx.set_global(crate::tokens::TokenRegistry::new(&settings.colors));
        // Published before the first pane exists, so every pane — including
        // the first — finds current settings the moment it subscribes.
        cx.set_global(crate::config::ActiveSettings(settings.clone()));

        let (exit_sender, exit_receiver) = async_channel::unbounded();
        let tabs = Tabs::new(make_pane(
            command.clone(),
            settings.clone(),
            Some(pane_allocation(
                window.viewport_size(),
                1,
                crate::pane_tree::Rect::FULL,
            )),
            PaneServices {
                panes: &panes,
                window: control.window(),
                surfaces: surfaces.as_ref(),
                exit: exit_sender.clone(),
            },
            window,
            cx,
        ));
        let exit_task = cx.spawn(async move |workspace, cx| {
            while let Ok((tab, pane)) = exit_receiver.recv().await {
                if workspace
                    .update(cx, |workspace, cx| {
                        workspace.close_exited_pane(tab, pane, cx)
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        let reload_task = cx.spawn(async move |workspace, cx| {
            while let Ok(request) = reload_rx.recv().await {
                // An endpoint that gave up waiting has already told its caller
                // that nothing was changed. Reloading now would make that
                // untrue, so a request it abandoned is dropped unapplied.
                if !request.reply.claim() {
                    continue;
                }
                // Timed around the whole update: the panes follow a reload
                // only as the update ends, when each re-measures its font, and
                // that is most of what a reload costs.
                let started = std::time::Instant::now();
                let answer = workspace
                    .update(cx, |workspace, cx| match request.what {
                        ConfigVerb::Reload => workspace.reload(cx),
                        // Printed from what the window is *using*, which after
                        // a reload is not necessarily what the file says, and
                        // which includes the window's font zoom.
                        ConfigVerb::Print => workspace.active_settings().to_toml(),
                    })
                    .unwrap_or_else(|_| "this window is closing".to_owned());
                if matches!(request.what, ConfigVerb::Reload)
                    && crate::config::reload_was_applied(&answer)
                {
                    tracing::debug!(target: "sprite_app::perf", elapsed_ms = started.elapsed().as_millis() as u64, "configuration reloaded");
                    // Read beside the reload, so memory a reload keeps shows
                    // up in the log without waiting out the minute's sample.
                    if crate::diagnostics::perf_enabled()
                        && let Ok(panes) = workspace
                            .read_with(cx, |workspace, _| workspace.tabs.all_panes().len())
                    {
                        crate::diagnostics::log_resources("reload", panes);
                    }
                }
                // The endpoint thread is waiting on this with a timeout of its
                // own, so a failure here costs it a wait rather than a thread.
                request.reply.send(answer).ok();
            }
        });

        // One task per lane. Each yields after every request it serves (see
        // `drain_lane`), so a handshake is served between a busy stream's
        // requests instead of after the stream runs dry.
        let crate::surface::lanes::SurfaceReceivers { stream, one_shot } = surface_receivers;
        let surface_tasks = [
            lane_drain::drain_lane(stream, window, cx, Self::serve_surface_request),
            lane_drain::drain_lane(one_shot, window, cx, Self::serve_surface_request),
        ];

        let bounds = cx.observe_window_bounds(window, |workspace, window, cx| {
            let viewport = window.viewport_size();
            if workspace.viewport != viewport {
                workspace.viewport = viewport;
                workspace.refresh_layout(cx);
                cx.notify();
            }
        });
        // Switching to another window or application is leaving the pane, and
        // a close question asked before that is not answered by a press made
        // after coming back.
        let activation = cx.observe_window_activation(window, |workspace, window, cx| {
            if !window.is_window_active() {
                workspace.dismiss_pending_close(cx);
            }
        });
        let clock = Self::spawn_clock(cx);
        let control_task =
            lane_drain::drain_lane(control_receiver, window, cx, Self::serve_control);
        let mut workspace = Self {
            control,
            #[cfg(test)]
            control_sender,
            _control_task: control_task,
            tabs,
            panes,
            command,
            font_zoom: None,
            settings,
            low_memory,
            focus: cx.focus_handle(),
            mode: Mode::Idle,
            quit_gesture: QuitGesture::default(),
            quit_timer: None,
            quit_key_claimed: false,
            pending_cleanups: Vec::new(),
            resources_sampled: None,
            stopping: false,
            quit_request: None,
            #[cfg(test)]
            cleanup_gates: Default::default(),
            #[cfg(test)]
            cleanup_threads: Vec::new(),
            window_title: None,
            wanted_title: "Sprite".into(),
            pane_titles: Default::default(),
            labels: Vec::new(),
            viewport: window.viewport_size(),
            placements: Vec::new(),
            dividers: Vec::new(),
            published: Vec::new(),
            _bounds: bounds,
            _activation: activation,
            _clock: clock,
            config_path,
            _reload: reload_task,
            #[cfg(test)]
            reload_sender: reload_tx,
            surfaces,
            _surface_requests: surface_tasks,
            exit_sender,
            _exits: exit_task,
        };
        workspace.refresh_layout(cx);
        workspace
    }

    fn refresh_layout(&mut self, cx: &mut Context<Self>) {
        self.prune_closed_panes();
        self.refresh_titles(cx);
        let (width, height, strip) = self.cached_pane_area();
        let placements: Vec<PanePlacement> = self
            .tabs
            .layout()
            .into_iter()
            .map(|(pane, rect, handle)| {
                let allocated = pane_allocation(self.viewport, self.tabs.len(), rect);
                (
                    pane,
                    rect.x * width,
                    rect.y * height,
                    f32::from(allocated.width),
                    f32::from(allocated.height),
                    Rc::clone(handle),
                )
            })
            .collect();
        let previous: std::collections::HashMap<_, _> = self
            .placements
            .iter()
            .map(|(pane, _, _, width, height, handle)| {
                #[cfg(test)]
                PLACEMENT_MATCH_WORK.with(|count| count.set(count.get() + 1));
                (*pane, (width, height, handle))
            })
            .collect();
        for (pane, _, _, width, height, handle) in &placements {
            #[cfg(test)]
            PLACEMENT_MATCH_WORK.with(|count| count.set(count.get() + 1));
            let unchanged = previous.get(pane).is_some_and(|(w, h, old_handle)| {
                *w == width && *h == height && Rc::ptr_eq(old_handle, handle)
            });
            if !unchanged {
                handle.set_allocated(sprite_ui::size(px(*width), px(*height)), cx);
            }
        }
        self.placements = placements;
        self.dividers = divider_placements(&self.tabs.dividers(), width, height, strip)
            .into_iter()
            .enumerate()
            .map(|(index, placed)| (placed, display_text(format!("divider-{index}"))))
            .collect();
        for (tab, pane, _) in self.tabs.all_panes() {
            self.panes.set_tab(pane, tab);
        }
        let published: Vec<_> = self
            .tabs
            .placements()
            .into_iter()
            .map(|(pane, tab_order, rect, focused)| {
                (
                    pane,
                    Placement {
                        tab_order,
                        rect,
                        focused,
                    },
                )
            })
            .collect();
        // Pane reads report normalized geometry and each tab's own focus, independent of viewport size.
        if published != self.published {
            self.panes.set_layout(&published);
            self.published = published;
        }
        self.publish_standing();
    }

    fn cached_pane_area(&self) -> (f32, f32, f32) {
        pane_area(self.viewport, self.tabs.len())
    }
}

fn pane_area(viewport: Size<Pixels>, tabs: usize) -> (f32, f32, f32) {
    let strip = if tabs > 1 { TAB_STRIP_HEIGHT } else { 0.0 };
    (
        f32::from(viewport.width),
        (f32::from(viewport.height) - strip).max(1.0),
        strip,
    )
}

fn pane_allocation(
    viewport: Size<Pixels>,
    tabs: usize,
    rect: crate::pane_tree::Rect,
) -> Size<Pixels> {
    let (width, height, _) = pane_area(viewport, tabs);
    sprite_ui::size(
        px((rect.width * width - DIVIDER_PX).max(1.0)),
        px((rect.height * height - DIVIDER_PX).max(1.0)),
    )
}

/// (x, y, width, height), and the pane itself.
type PanePlacement = (
    PaneId,
    f32,
    f32,
    f32,
    f32,
    Rc<dyn PaneHandle<Request = SurfaceRequest>>,
);

impl Focusable for Workspace {
    fn focus_handle(&self, _cx: &sprite_ui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Before anything paints, so a picture let go since the last frame
        // gives back its GPU copy now, and an empty window still releases.
        crate::picture::release_dropped(window, cx);
        let (_, height, strip) = self.cached_pane_area();
        let Some(active) = self.tabs.active() else {
            return div().into_any_element();
        };
        let focused = active.focus();
        if self.window_title.as_ref() != Some(&self.wanted_title) {
            window.set_window_title(&self.wanted_title);
            self.window_title = Some(self.wanted_title.clone());
        }

        // A new Surface joins the focus subtree only after this frame is drawn.
        cx.defer_in(window, |workspace, window, cx| {
            workspace.focus_active_pane(window, cx);
        });

        // Built before the outer element so each listener's borrow of `cx`
        // ends here rather than spanning the rest of the chain.
        let pane_children: Vec<sprite_ui::Div> = self
            .placements
            .iter()
            .cloned()
            .map(|(pane, x, y, pane_width, pane_height, handle)| {
                let is_focused = Some(pane) == focused;
                div()
                    .debug_selector(|| format!("workspace-pane-{}", pane.0))
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(pane_width))
                    .h(px(pane_height))
                    .overflow_hidden()
                    .bg(rgb(BACKGROUND))
                    .capture_any_mouse_down(cx.listener(
                        move |workspace, event: &sprite_ui::MouseDownEvent, _window, cx| {
                            if event.button == sprite_ui::MouseButton::Left {
                                workspace.focus_pane(pane, cx);
                            }
                        },
                    ))
                    // Cached: a frame redraws only the panes that changed, so
                    // one busy pane does not repaint every other pane's grid.
                    .child(
                        handle
                            .view()
                            .cached(sprite_ui::StyleRefinement::default().size_full()),
                    )
                    .when(!is_focused, |element| {
                        // Parent opacity makes Surface backgrounds reveal the content they cover.
                        // Tint the completed pane so its internal layers stay opaque.
                        element.child(
                            sprite_ui::canvas(
                                |_, _, _| (),
                                |bounds, (), window, _| {
                                    window.paint_quad(sprite_ui::fill(
                                        bounds,
                                        sprite_ui::Hsla::from(rgb(BACKGROUND)).opacity(0.08),
                                    ));
                                },
                            )
                            .absolute()
                            .top(px(0.0))
                            .left(px(0.0))
                            .size_full(),
                        )
                    })
            })
            .collect();

        // Each pane is drawn a pixel short on its far edge, so the gap a
        // boundary shows through sits just before it. The strip is centred on
        // that gap, which puts the target where the eye already is.
        let divider_children = self.divider_elements(strip, cx);

        let tab_children = self.tab_elements(cx);
        let quit_scroll = cx.listener(|workspace, _: &sprite_ui::ScrollWheelEvent, _window, cx| {
            if workspace.quit_gesture.visible() {
                workspace.dismiss_pending_close(cx);
            }
        });

        let panes = div()
            .debug_selector(|| "workspace-panes".into())
            .relative()
            .w_full()
            .h(px(height))
            .bg(rgb(DIVIDER))
            .children(pane_children)
            // After the panes, so a strip is never buried by one.
            .children(divider_children);

        div()
            .flex()
            .flex_col()
            // The drag overlay is placed against this, in the window
            // coordinates every boundary's geometry is already in.
            .relative()
            .size_full()
            .bg(rgb(BACKGROUND))
            .track_focus(&self.focus)
            // Capture phase, not bubble: the workspace must claim its bindings
            // before the focused pane sees them. A pane encodes every key it
            // does not recognise and writes it to its child, so a binding left
            // to bubble would both act here *and* be typed into the shell —
            // one event reaching two consumers, which the terminal's input
            // rules forbid.
            .capture_key_down(cx.listener(Self::key_down))
            .capture_key_up(cx.listener(Self::quit_key_up))
            .on_modifiers_changed(cx.listener(Self::quit_modifiers_changed))
            // A button press is a deliberate act, like an unrelated key, so it
            // withdraws a close question wherever it lands. Capture phase, so a
            // pane or divider that handles the press itself cannot hide it.
            .capture_any_mouse_down(cx.listener(
                |workspace, _: &sprite_ui::MouseDownEvent, _window, cx| {
                    workspace.dismiss_pending_close(cx);
                },
            ))
            .child(
                sprite_ui::canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        window.on_mouse_event(
                            move |event: &sprite_ui::ScrollWheelEvent, phase, window, cx| {
                                if phase == sprite_ui::DispatchPhase::Capture {
                                    quit_scroll(event, window, cx);
                                }
                            },
                        );
                    },
                )
                .absolute()
                .size_full(),
            )
            .when(strip > 0.0, |element| {
                element.child(
                    div()
                        .flex()
                        .flex_row()
                        .w_full()
                        .h(px(TAB_STRIP_HEIGHT))
                        .bg(rgb(BACKGROUND))
                        .children(tab_children),
                )
            })
            .child(panes)
            .when_some(self.mode.divider_drag(), |element, drag| {
                element.child(Self::divider_overlay(drag, cx))
            })
            .when(self.quit_gesture.visible(), |element| {
                element.child(
                    div()
                        .absolute()
                        .top(self.viewport.height * 0.22)
                        .left(px(0.0))
                        .w_full()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .debug_selector(|| "workspace-quit-toast".into())
                                .max_w_full()
                                .rounded_full()
                                .px(px(28.0))
                                .py(px(14.0))
                                .bg(rgb(0x27272a))
                                .text_color(rgb(0xf4f4f5))
                                .text_size(px(22.0))
                                .font_weight(sprite_ui::FontWeight::BOLD)
                                .shadow_lg()
                                .child(if cfg!(target_os = "macos") {
                                    "Hold ⌘Q or press twice to quit"
                                } else if cfg!(target_os = "windows") {
                                    "Press Alt+F4 or close twice to quit"
                                } else {
                                    "Hold Super+W or press twice to quit"
                                }),
                        ),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod layout_tests;

#[cfg(test)]
mod startup_tests;

#[cfg(test)]
mod perf_tests;
