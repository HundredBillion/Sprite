use super::*;

impl Workspace {
    pub(super) fn split(
        &mut self,
        orientation: Orientation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.stopping {
            return;
        }
        // A split starts a fresh session; panes never share one.
        self.tabs.split(
            orientation,
            make_pane(
                self.command.clone(),
                self.settings.clone(),
                PaneServices {
                    panes: &self.panes,
                    endpoint: self.endpoint.as_ref(),
                    surfaces: self.surfaces.as_ref(),
                    exit: self.exit_sender.clone(),
                },
                window,
                cx,
            ),
        );
        self.refresh_layout(cx);
        cx.notify();
    }
    pub(super) fn open_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stopping {
            return;
        }
        self.tabs.open(make_pane(
            self.command.clone(),
            self.settings.clone(),
            PaneServices {
                panes: &self.panes,
                endpoint: self.endpoint.as_ref(),
                surfaces: self.surfaces.as_ref(),
                exit: self.exit_sender.clone(),
            },
            window,
            cx,
        ));
        self.refresh_layout(cx);
        cx.notify();
    }
}
pub(super) struct PaneServices<'a> {
    pub(super) panes: &'a Arc<WindowPanes>,
    pub(super) endpoint: Option<&'a Endpoint>,
    pub(super) surfaces: Option<&'a SurfaceEndpoint>,
    pub(super) exit: async_channel::Sender<(TabId, PaneId)>,
}

/// Builds one Pane, wherever a Pane is built.
///
/// Free rather than a method on `Workspace`: every call site holds `&mut
/// self.tabs` while this closure runs, so a `&self` method could not be
/// called from inside it. Everything a Pane needs is passed in instead, which
/// is also what lets `Workspace::new` use this before `self` exists.
pub(super) fn make_pane<'a>(
    command: Option<Vec<std::ffi::OsString>>,
    settings: crate::config::Settings,
    services: PaneServices<'a>,
    window: &'a mut Window,
    cx: &'a mut Context<Workspace>,
) -> impl FnOnce(TabId, PaneId) -> Rc<dyn PaneHandle<Request = SurfaceRequest>> + 'a {
    move |tab, pane| {
        let environment = session_environment(services.endpoint, services.surfaces, tab, pane);
        let link = pane_link(services.panes, services.endpoint, tab, pane);
        Rc::new(cx.new(|cx| {
            TerminalView::new(
                command,
                settings,
                environment,
                link,
                PaneExit {
                    sender: services.exit,
                    identity: (tab, pane),
                },
                window,
                cx,
            )
        }))
    }
}

/// How a pane will be reached by observation, when the window has an endpoint.
///
/// A window with no endpoint links no panes: with nothing able to ask, a
/// registry of panes would be a list nobody can use.
pub(super) fn pane_link(
    panes: &Arc<WindowPanes>,
    endpoint: Option<&Endpoint>,
    tab: TabId,
    pane: PaneId,
) -> Option<PaneLink> {
    endpoint.map(|_| PaneLink {
        pane,
        tab,
        panes: Arc::clone(panes),
    })
}

/// Automatic credentials identify the window launching this session.
///
/// Empty overrides clear inherited parent-window credentials when a listener is absent.
/// The terminal engine inherits any variable omitted from its override list.
pub(super) fn session_environment(
    endpoint: Option<&Endpoint>,
    surfaces: Option<&SurfaceEndpoint>,
    tab: TabId,
    pane: PaneId,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let mut environment = [
        "SPRITE_OBSERVATION_SOCKET",
        "SPRITE_OBSERVATION_KEY",
        "SPRITE_SURFACE_SOCKET",
        "SPRITE_SURFACE_KEY",
        "SPRITE_TAB",
        "SPRITE_PANE",
    ]
    .into_iter()
    .map(|name| (name.into(), std::ffi::OsString::new()))
    .collect::<Vec<_>>();
    environment.extend(
        endpoint
            .into_iter()
            .flat_map(|endpoint| endpoint.environment(tab, pane)),
    );
    environment.extend(
        surfaces
            .into_iter()
            .flat_map(|surfaces| surfaces.environment(tab, pane)),
    );
    environment
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_environment_scopes_each_endpoint_independently() {
        let directory = std::env::temp_dir().join(format!("sp-env-{}", std::process::id()));
        let endpoint = Endpoint::open_in(directory.clone(), |_| String::new()).unwrap();
        let (sender, _receiver) = async_channel::bounded(1);
        let surfaces = SurfaceEndpoint::open_in(
            directory.clone(),
            Arc::new(crate::observation::endpoint::ObservationKey::generate().unwrap()),
            sender,
        )
        .unwrap();
        for (observation, surface) in [(false, false), (true, false), (false, true), (true, true)] {
            let overrides = session_environment(
                observation.then_some(&endpoint),
                surface.then_some(&surfaces),
                TabId(17),
                PaneId(23),
            );
            let mut command = std::process::Command::new("/usr/bin/env");
            command.env_clear();
            for name in [
                "SPRITE_OBSERVATION_SOCKET",
                "SPRITE_OBSERVATION_KEY",
                "SPRITE_SURFACE_SOCKET",
                "SPRITE_SURFACE_KEY",
                "SPRITE_TAB",
                "SPRITE_PANE",
            ] {
                command.env(name, "parent-window-value");
            }
            command.envs(overrides);
            let output = command.output().unwrap();
            assert!(output.status.success());
            let values = String::from_utf8(output.stdout).unwrap();
            let environment: std::collections::BTreeMap<_, _> = values
                .lines()
                .map(|line| line.split_once('=').unwrap())
                .collect();
            for name in ["SPRITE_OBSERVATION_SOCKET", "SPRITE_OBSERVATION_KEY"] {
                assert_eq!(!environment[name].is_empty(), observation, "{name}");
                assert_ne!(environment[name], "parent-window-value");
            }
            for name in ["SPRITE_SURFACE_SOCKET", "SPRITE_SURFACE_KEY"] {
                assert_eq!(!environment[name].is_empty(), surface, "{name}");
                assert_ne!(environment[name], "parent-window-value");
            }
            assert_eq!(
                environment["SPRITE_TAB"],
                if observation || surface { "17" } else { "" }
            );
            assert_eq!(
                environment["SPRITE_PANE"],
                if observation || surface { "23" } else { "" }
            );
        }
        drop(surfaces);
        drop(endpoint);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[gpui::test]
    fn new_split_and_tab_launches_clear_revoked_observation(cx: &mut gpui::TestAppContext) {
        const CHILD: &str = "SPRITE_PANE_LAUNCH_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let directory = std::env::temp_dir().join(format!("sp-pane-{}", std::process::id()));
            std::fs::create_dir_all(&directory).unwrap();
            let stdout = directory.join("test.stdout");
            let stderr = directory.join("test.stderr");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "workspace::pane_factory::tests::new_split_and_tab_launches_clear_revoked_observation", "--nocapture"])
                .env(CHILD, &directory).env("XDG_RUNTIME_DIR", &directory).env("TMPDIR", &directory)
                .stdout(std::fs::File::create(&stdout).unwrap())
                .stderr(std::fs::File::create(&stderr).unwrap())
                .spawn().unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if std::time::Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!(
                        "pane launch subprocess exceeded 60 seconds; logs: {}",
                        directory.display()
                    );
                }
                crate::test_blocking_wait::pause(std::time::Duration::from_millis(5));
            };
            let log = std::fs::read_to_string(&stdout).unwrap();
            let errors = std::fs::read_to_string(&stderr).unwrap();
            std::fs::remove_dir_all(directory).unwrap();
            assert!(status.success(), "{log}\n{errors}");
            assert!(log.contains("1 passed"));
            return;
        }
        let directory = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
        let shell = format!(
            "env > '{0}'/$$.before.tmp && mv '{0}'/$$.before.tmp '{0}'/$$.before; while [ ! -e '{0}'/gate ]; do sleep 0.01; done; env > '{0}'/$$.after.tmp && mv '{0}'/$$.after.tmp '{0}'/$$.after; sleep 30",
            directory.display()
        );
        let (workspace, cx) = cx.add_window_view(|window, cx| {
            Workspace::new(
                Some(vec!["/bin/sh".into(), "-c".into(), shell.into()]),
                crate::config::Settings::default(),
                None,
                window,
                cx,
            )
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let read = |suffix: &str| -> Vec<std::collections::BTreeMap<String, String>> {
                std::fs::read_dir(&directory)
                    .unwrap()
                    .filter_map(|entry| {
                        let path = entry.unwrap().path();
                        (path.extension().and_then(|value| value.to_str()) == Some(suffix)).then(
                            || {
                                std::fs::read_to_string(path)
                                    .unwrap()
                                    .lines()
                                    .filter_map(|line| {
                                        line.split_once('=')
                                            .map(|(key, value)| (key.to_owned(), value.to_owned()))
                                    })
                                    .collect()
                            },
                        )
                    })
                    .collect()
            };
            let wait = |cx: &mut gpui::VisualTestContext, suffix: &str, count: usize| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while read(suffix).len() != count {
                    cx.run_until_parked();
                    assert!(
                        std::time::Instant::now() < deadline,
                        "waiting for {count} {suffix} environments"
                    );
                    crate::test_blocking_wait::pause(std::time::Duration::from_millis(5));
                }
            };
            wait(cx, "before", 1);
            let old = read("before").pop().unwrap();
            let socket = old["SPRITE_OBSERVATION_SOCKET"].clone();
            assert!(!old["SPRITE_OBSERVATION_KEY"].is_empty());
            workspace.update(cx, |workspace, cx| {
                workspace.set_observation_enabled(false, cx)
            });
            assert!(!std::path::Path::new(&socket).exists());
            cx.update(|window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.split(Orientation::Horizontal, window, cx);
                    workspace.open_tab(window, cx);
                })
            });
            wait(cx, "before", 3);
            std::fs::write(directory.join("gate"), "ready").unwrap();
            wait(cx, "after", 3);
            let environments = read("after");
            let existing = environments
                .iter()
                .find(|values| values["SPRITE_PANE"] == old["SPRITE_PANE"])
                .unwrap();
            assert_eq!(
                existing, &old,
                "an existing child retains its revoked credentials"
            );
            let mut identities = Vec::new();
            for values in environments
                .iter()
                .filter(|values| values["SPRITE_PANE"] != old["SPRITE_PANE"])
            {
                assert!(values["SPRITE_OBSERVATION_SOCKET"].is_empty());
                assert!(values["SPRITE_OBSERVATION_KEY"].is_empty());
                assert_eq!(
                    values["SPRITE_SURFACE_SOCKET"],
                    old["SPRITE_SURFACE_SOCKET"]
                );
                assert_eq!(values["SPRITE_SURFACE_KEY"], old["SPRITE_SURFACE_KEY"]);
                identities.push((values["SPRITE_TAB"].clone(), values["SPRITE_PANE"].clone()));
                for name in ["TERM", "TERM_PROGRAM", "TERM_PROGRAM_VERSION", "COLORTERM"] {
                    assert_eq!(values[name], old[name]);
                }
            }
            identities.sort();
            assert_eq!(
                identities,
                vec![
                    ("0".to_owned(), "1".to_owned()),
                    ("1".to_owned(), "2".to_owned())
                ]
            );
        }));
        let cleanups = workspace.update(cx, |workspace, cx| workspace.begin_shutdown(cx));
        cx.background_executor.allow_parking();
        cx.background_executor.block_test(async move {
            for cleanup in cleanups {
                cleanup.await;
            }
        });
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}
