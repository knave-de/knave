use std::io::{self, Write};

use knave_desktop_api::{CardinalDirection, ClientError, FocusCycleDirection, MasterPosition};
use knave_desktop_api::{
    DesktopClient, DesktopCommand, DesktopQuery, DesktopRequest, DesktopResponse,
    DesktopSubscription, ResizeEdge, WindowId, WindowTarget, WorkspaceId,
};

fn usage() -> &'static str {
    "usage:
  knave reload
  knave dispatch reload
  knave snapshot
  knave dispatch move-window [--target focused|pointer | --window <id>]
  knave dispatch resize-window [--target focused|pointer | --window <id>] [--edge <edge>]
  knave dispatch toggle-floating
  knave dispatch close
  knave dispatch minimize
  knave dispatch maximize
  knave dispatch unmaximize
  knave dispatch toggle-maximize
  knave dispatch restore-minimized
  knave dispatch screenshot <region|output|window> <save|clipboard>
  knave dispatch move-to-workspace <1-10>
  knave dispatch move-to-next-monitor
  knave dispatch move-to-previous-monitor
  knave dispatch focus-next-monitor
  knave dispatch focus-previous-monitor
  knave dispatch resize-master <delta>
  knave dispatch set-master-position <left|right|top|bottom>
  knave dispatch cycle-master-position [next|previous]
  knave dispatch promote-master
  knave dispatch toggle-overview
  knave dispatch previous-workspace
  knave dispatch next-workspace
  knave dispatch last-workspace
  knave dispatch reset-master
  knave dispatch reset-layout
  knave dispatch focus-next
  knave dispatch focus-previous
  knave dispatch focus-left
  knave dispatch focus-right
  knave dispatch focus-up
  knave dispatch focus-down
  knave dispatch move-left
  knave dispatch move-right
  knave dispatch move-up
  knave dispatch move-down
  knave dispatch workspace <1-10>
  knave dispatch focus-window <id>
  knave dispatch restore-window <id>
  knave dispatch exec <program> [args...]
  knave dispatch set-game-mode <on|off|auto>
  knave dispatch toggle-game-mode
  knave dispatch lock
  knave dispatch quit
  knave windows
  knave workspaces
  knave devices
  knave keybinds
  knave watch
  knave active-window
  knave active-workspace
  knave desktop-version"
}

fn parse_number<T: std::str::FromStr>(value: Option<String>, name: &str) -> Result<T, String> {
    value
        .ok_or_else(|| format!("missing {name}"))?
        .parse()
        .map_err(|_| format!("invalid {name}"))
}

fn ensure_no_args(args: &mut impl Iterator<Item = String>, command: &str) -> Result<(), String> {
    match args.next() {
        Some(argument) => Err(format!("{command} does not accept argument: {argument}")),
        None => Ok(()),
    }
}

fn parse_workspace(value: Option<String>) -> Result<WorkspaceId, String> {
    let workspace: u32 = parse_number(value, "workspace")?;
    if (1..=10).contains(&workspace) {
        Ok(WorkspaceId(workspace))
    } else {
        Err(format!(
            "workspace must be between 1 and 10, got {workspace}"
        ))
    }
}

fn parse_interaction(
    args: impl Iterator<Item = String>,
    resize: bool,
) -> Result<DesktopRequest, String> {
    let mut args = args;
    let mut target = None;
    let mut edge: Option<ResizeEdge> = None;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--target" if target.is_none() => {
                target = Some(match args.next().as_deref() {
                    Some("focused") => WindowTarget::Focused,
                    Some("pointer") => WindowTarget::Pointer,
                    _ => return Err("--target requires focused or pointer".into()),
                })
            }
            "--window" if target.is_none() => {
                target = Some(WindowTarget::Window(WindowId(parse_number(
                    args.next(),
                    "window id",
                )?)))
            }
            "--edge" if resize && edge.is_none() => {
                edge = Some(args.next().ok_or("missing resize edge")?.parse()?)
            }
            _ => return Err(format!("unexpected interaction argument: {flag}")),
        }
    }
    let target = target.unwrap_or_default();
    Ok(DesktopRequest::Dispatch(if resize {
        DesktopCommand::ResizeWindow { target, edge }
    } else {
        DesktopCommand::MoveWindow { target }
    }))
}

fn parse_request(mut args: impl Iterator<Item = String>) -> Result<DesktopRequest, String> {
    match args.next().as_deref() {
        Some("reload") => {
            ensure_no_args(&mut args, "reload")?;
            Ok(DesktopRequest::Dispatch(
                DesktopCommand::ReloadConfiguration,
            ))
        }
        Some("snapshot") => {
            ensure_no_args(&mut args, "snapshot")?;
            Ok(DesktopRequest::Query(DesktopQuery::Snapshot))
        }
        Some("dispatch") => match args.next().as_deref() {
            Some(name @ ("screenshot" | "move-to-workspace" | "resize-master")) => {
                let command = match name {
                    "screenshot" => DesktopCommand::Screenshot {
                        mode: args.next().ok_or("missing screenshot mode")?.parse()?,
                        destination: args
                            .next()
                            .ok_or("missing screenshot destination")?
                            .parse()?,
                    },
                    "move-to-workspace" => DesktopCommand::MoveFocusedToWorkspace {
                        workspace: parse_workspace(args.next())?,
                    },
                    _ => {
                        let delta: i16 = parse_number(args.next(), "resize-master change")?;
                        if delta == 0 || !(-80..=80).contains(&delta) {
                            return Err("resize-master change must be -80..-1 or 1..80".into());
                        }
                        DesktopCommand::ResizeMaster { delta }
                    }
                };
                ensure_no_args(&mut args, name)?;
                Ok(DesktopRequest::Dispatch(command))
            }
            Some("toggle-overview") => {
                ensure_no_args(&mut args, "dispatch toggle-overview")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::ToggleOverview))
            }
            Some("previous-workspace") => {
                ensure_no_args(&mut args, "dispatch previous-workspace")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::PreviousWorkspace))
            }
            Some("next-workspace") => {
                ensure_no_args(&mut args, "dispatch next-workspace")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::NextWorkspace))
            }
            Some("move-to-next-monitor") => {
                ensure_no_args(&mut args, "dispatch move-to-next-monitor")?;
                Ok(DesktopRequest::Dispatch(
                    DesktopCommand::MoveFocusedToNextMonitor,
                ))
            }
            Some("move-to-previous-monitor") => {
                ensure_no_args(&mut args, "dispatch move-to-previous-monitor")?;
                Ok(DesktopRequest::Dispatch(
                    DesktopCommand::MoveFocusedToPreviousMonitor,
                ))
            }
            Some("focus-next-monitor") => {
                ensure_no_args(&mut args, "dispatch focus-next-monitor")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::FocusNextMonitor))
            }
            Some("focus-previous-monitor") => {
                ensure_no_args(&mut args, "dispatch focus-previous-monitor")?;
                Ok(DesktopRequest::Dispatch(
                    DesktopCommand::FocusPreviousMonitor,
                ))
            }
            Some("last-workspace") => {
                ensure_no_args(&mut args, "dispatch last-workspace")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::LastWorkspace))
            }
            Some("set-master-position") => {
                let position: MasterPosition = args
                    .next()
                    .ok_or("missing master position (left, right, top, or bottom)")?
                    .parse()?;
                ensure_no_args(&mut args, "dispatch set-master-position")?;
                Ok(DesktopRequest::Dispatch(
                    DesktopCommand::SetMasterPosition { position },
                ))
            }
            Some("cycle-master-position") => {
                let direction = match args.next() {
                    Some(value) => value.parse()?,
                    None => FocusCycleDirection::Next,
                };
                ensure_no_args(&mut args, "dispatch cycle-master-position")?;
                Ok(DesktopRequest::Dispatch(
                    DesktopCommand::CycleMasterPosition { direction },
                ))
            }
            Some("promote-master") => {
                ensure_no_args(&mut args, "dispatch promote-master")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::PromoteMaster))
            }
            Some("reset-master") => {
                ensure_no_args(&mut args, "dispatch reset-master")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::ResetMaster))
            }
            Some("reset-layout") => {
                ensure_no_args(&mut args, "dispatch reset-layout")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::ResetLayout))
            }
            Some("focus-next") => {
                ensure_no_args(&mut args, "dispatch focus-next")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::FocusCycle {
                    direction: FocusCycleDirection::Next,
                }))
            }
            Some("focus-previous") => {
                ensure_no_args(&mut args, "dispatch focus-previous")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::FocusCycle {
                    direction: FocusCycleDirection::Previous,
                }))
            }
            Some("focus-left") => {
                ensure_no_args(&mut args, "dispatch focus-left")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::FocusDirection {
                    direction: CardinalDirection::Left,
                }))
            }
            Some("focus-right") => {
                ensure_no_args(&mut args, "dispatch focus-right")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::FocusDirection {
                    direction: CardinalDirection::Right,
                }))
            }
            Some("focus-up") => {
                ensure_no_args(&mut args, "dispatch focus-up")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::FocusDirection {
                    direction: CardinalDirection::Up,
                }))
            }
            Some("focus-down") => {
                ensure_no_args(&mut args, "dispatch focus-down")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::FocusDirection {
                    direction: CardinalDirection::Down,
                }))
            }
            Some("move-left") => {
                ensure_no_args(&mut args, "dispatch move-left")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::MoveDirection {
                    direction: CardinalDirection::Left,
                }))
            }
            Some("move-right") => {
                ensure_no_args(&mut args, "dispatch move-right")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::MoveDirection {
                    direction: CardinalDirection::Right,
                }))
            }
            Some("move-up") => {
                ensure_no_args(&mut args, "dispatch move-up")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::MoveDirection {
                    direction: CardinalDirection::Up,
                }))
            }
            Some("move-down") => {
                ensure_no_args(&mut args, "dispatch move-down")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::MoveDirection {
                    direction: CardinalDirection::Down,
                }))
            }
            Some("move-window") => parse_interaction(args, false),
            Some("resize-window") => parse_interaction(args, true),
            Some("reload") => {
                ensure_no_args(&mut args, "dispatch reload")?;
                Ok(DesktopRequest::Dispatch(
                    DesktopCommand::ReloadConfiguration,
                ))
            }
            Some("toggle-floating") => {
                ensure_no_args(&mut args, "dispatch toggle-floating")?;
                Ok(DesktopRequest::Dispatch(
                    DesktopCommand::ToggleFloatingFocused,
                ))
            }
            Some("close") => {
                ensure_no_args(&mut args, "dispatch close")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::CloseFocused))
            }
            Some("minimize") => {
                ensure_no_args(&mut args, "dispatch minimize")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::MinimizeFocused))
            }
            Some("maximize") => {
                ensure_no_args(&mut args, "dispatch maximize")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::MaximizeFocused))
            }
            Some("unmaximize") => {
                ensure_no_args(&mut args, "dispatch unmaximize")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::UnmaximizeFocused))
            }
            Some("toggle-maximize") => {
                ensure_no_args(&mut args, "dispatch toggle-maximize")?;
                Ok(DesktopRequest::Dispatch(
                    DesktopCommand::ToggleMaximizeFocused,
                ))
            }
            Some("restore-minimized") => {
                ensure_no_args(&mut args, "dispatch restore-minimized")?;
                Ok(DesktopRequest::Dispatch(
                    DesktopCommand::RestoreLastMinimized,
                ))
            }
            Some("workspace") => {
                let workspace = parse_workspace(args.next())?;
                ensure_no_args(&mut args, "dispatch workspace")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::FocusWorkspace {
                    workspace,
                }))
            }
            Some("focus-window") => {
                let window = WindowId(parse_number(args.next(), "window id")?);
                ensure_no_args(&mut args, "dispatch focus-window")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::FocusWindow {
                    window,
                }))
            }
            Some("restore-window") => {
                let window = WindowId(parse_number(args.next(), "window id")?);
                ensure_no_args(&mut args, "dispatch restore-window")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::RestoreWindow {
                    window,
                }))
            }
            Some("exec") => {
                let argv: Vec<_> = args.collect();
                if argv.is_empty() {
                    Err("dispatch exec requires a program".into())
                } else {
                    Ok(DesktopRequest::Dispatch(DesktopCommand::Spawn { argv }))
                }
            }
            Some("set-game-mode") => {
                let enabled = match args.next().as_deref() {
                    Some("on") => Some(true),
                    Some("off") => Some(false),
                    Some("auto") => None,
                    Some(other) => {
                        return Err(format!(
                            "invalid game mode {other:?}; expected on, off, or auto"
                        ));
                    }
                    None => return Err("missing game mode (on, off, or auto)".into()),
                };
                ensure_no_args(&mut args, "dispatch set-game-mode")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::SetGameMode {
                    enabled,
                }))
            }
            Some("toggle-game-mode") => {
                ensure_no_args(&mut args, "dispatch toggle-game-mode")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::ToggleGameMode))
            }
            Some("lock") => {
                ensure_no_args(&mut args, "dispatch lock")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::Lock))
            }
            Some("quit") => {
                ensure_no_args(&mut args, "dispatch quit")?;
                Ok(DesktopRequest::Dispatch(DesktopCommand::Quit))
            }
            Some(command) => Err(format!("unknown dispatch command: {command}")),
            None => Err("missing dispatch command".into()),
        },
        Some("windows") => {
            ensure_no_args(&mut args, "windows")?;
            Ok(DesktopRequest::Query(DesktopQuery::Windows))
        }
        Some("workspaces") => {
            ensure_no_args(&mut args, "workspaces")?;
            Ok(DesktopRequest::Query(DesktopQuery::Workspaces))
        }
        Some("devices") => {
            ensure_no_args(&mut args, "devices")?;
            Ok(DesktopRequest::Query(DesktopQuery::Devices))
        }
        Some("keybinds") => {
            ensure_no_args(&mut args, "keybinds")?;
            Ok(DesktopRequest::Query(DesktopQuery::Keybinds))
        }
        Some("active-window") => {
            ensure_no_args(&mut args, "active-window")?;
            Ok(DesktopRequest::Query(DesktopQuery::ActiveWindow))
        }
        Some("active-workspace") => {
            ensure_no_args(&mut args, "active-workspace")?;
            Ok(DesktopRequest::Query(DesktopQuery::ActiveWorkspace))
        }
        Some("desktop-version") => {
            ensure_no_args(&mut args, "desktop-version")?;
            Ok(DesktopRequest::Query(DesktopQuery::Version))
        }
        Some(command) => Err(format!("unknown command: {command}")),
        None => Err("missing command".into()),
    }
}

fn print_response(response: &DesktopResponse) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(response).map_err(|error| error.to_string())?
    );
    Ok(())
}

pub fn run(args: &[String]) -> Result<(), String> {
    if matches!(args.first().map(String::as_str), Some("--help" | "-h")) {
        println!("{}", usage());
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("watch") {
        let mut tail = args[1..].iter().cloned();
        ensure_no_args(&mut tail, "watch")?;
        return run_watch();
    }
    let request = parse_request(args.iter().cloned())?;
    let mut client = DesktopClient::connect().map_err(|error| error.to_string())?;
    let response = client
        .request(&request)
        .map_err(|error| error.to_string())?;
    print_response(&response)
}

fn run_watch() -> Result<(), String> {
    let mut subscription = DesktopSubscription::connect().map_err(|error| error.to_string())?;
    let mut stdout = io::stdout().lock();
    loop {
        let snapshot = match subscription.next_snapshot() {
            Ok(snapshot) => snapshot,
            Err(ClientError::Disconnected) => return Ok(()),
            Err(error) => return Err(error.to_string()),
        };
        let line = serde_json::to_string(&snapshot).map_err(|error| error.to_string())?;
        if let Err(error) = writeln!(stdout, "{line}").and_then(|()| stdout.flush()) {
            if error.kind() == io::ErrorKind::BrokenPipe {
                return Ok(());
            }
            return Err(error.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_replacement_commands() {
        assert_eq!(
            parse_request(["reload"].map(str::to_owned).into_iter()).unwrap(),
            DesktopRequest::Dispatch(DesktopCommand::ReloadConfiguration)
        );
        assert_eq!(
            parse_request(
                ["dispatch", "workspace", "2"]
                    .map(str::to_owned)
                    .into_iter()
            )
            .unwrap(),
            DesktopRequest::Dispatch(DesktopCommand::FocusWorkspace {
                workspace: WorkspaceId(2)
            })
        );
        assert_eq!(
            parse_request(["snapshot"].map(str::to_owned).into_iter()).unwrap(),
            DesktopRequest::Query(DesktopQuery::Snapshot)
        );
        assert_eq!(
            parse_request(["devices"].map(str::to_owned).into_iter()).unwrap(),
            DesktopRequest::Query(DesktopQuery::Devices)
        );
        assert_eq!(
            parse_request(["keybinds"].map(str::to_owned).into_iter()).unwrap(),
            DesktopRequest::Query(DesktopQuery::Keybinds)
        );
        assert!(parse_request(["keybinds", "extra"].map(str::to_owned).into_iter()).is_err());
        assert_eq!(
            run(&["watch".into(), "extra".into()]).unwrap_err(),
            "watch does not accept argument: extra"
        );
        assert_eq!(
            parse_request(
                ["dispatch", "set-game-mode", "on"]
                    .map(str::to_owned)
                    .into_iter()
            )
            .unwrap(),
            DesktopRequest::Dispatch(DesktopCommand::SetGameMode {
                enabled: Some(true)
            })
        );
        assert_eq!(
            parse_request(
                ["dispatch", "set-game-mode", "auto"]
                    .map(str::to_owned)
                    .into_iter()
            )
            .unwrap(),
            DesktopRequest::Dispatch(DesktopCommand::SetGameMode { enabled: None })
        );
        assert_eq!(
            parse_request(
                ["dispatch", "toggle-game-mode"]
                    .map(str::to_owned)
                    .into_iter()
            )
            .unwrap(),
            DesktopRequest::Dispatch(DesktopCommand::ToggleGameMode)
        );
        assert!(
            parse_request(
                ["dispatch", "set-game-mode", "maybe"]
                    .map(str::to_owned)
                    .into_iter()
            )
            .is_err()
        );
    }

    #[test]
    fn maximize_commands_reject_extra_arguments() {
        for (name, command) in [
            ("maximize", DesktopCommand::MaximizeFocused),
            ("unmaximize", DesktopCommand::UnmaximizeFocused),
            ("toggle-maximize", DesktopCommand::ToggleMaximizeFocused),
        ] {
            assert_eq!(
                parse_request(["dispatch", name].map(str::to_owned).into_iter()).unwrap(),
                DesktopRequest::Dispatch(command)
            );
            assert!(
                parse_request(["dispatch", name, "extra"].map(str::to_owned).into_iter()).is_err()
            );
        }
    }

    #[test]
    fn interaction_targets_edges_and_invalid_flags() {
        let parse = |args: &[&str]| parse_request(args.iter().map(|s| s.to_string()));
        assert_eq!(
            parse(&["dispatch", "move-window"]).unwrap(),
            DesktopRequest::Dispatch(DesktopCommand::MoveWindow {
                target: WindowTarget::Focused
            })
        );
        assert_eq!(
            parse(&[
                "dispatch",
                "resize-window",
                "--window",
                "42",
                "--edge",
                "top-left"
            ])
            .unwrap(),
            DesktopRequest::Dispatch(DesktopCommand::ResizeWindow {
                target: WindowTarget::Window(WindowId(42)),
                edge: Some(ResizeEdge::TopLeft)
            })
        );
        assert_eq!(
            parse(&["dispatch", "move-window", "--target", "pointer"]).unwrap(),
            DesktopRequest::Dispatch(DesktopCommand::MoveWindow {
                target: WindowTarget::Pointer
            })
        );
        for args in [
            vec!["move-window", "--edge", "top"],
            vec!["move-window", "--target"],
            vec!["move-window", "--window", "-1"],
            vec!["resize-window", "--edge", "bogus"],
            vec!["move-window", "--target", "pointer", "--window", "2"],
            vec!["resize-window", "--edge", "top", "--edge", "left"],
        ] {
            assert!(
                parse_request(std::iter::once("dispatch").chain(args).map(str::to_owned)).is_err()
            );
        }
    }

    #[test]
    fn rejects_missing_exec_program() {
        let error = parse_request(["dispatch", "exec"].map(str::to_owned).into_iter()).unwrap_err();
        assert_eq!(error, "dispatch exec requires a program");
    }

    #[test]
    fn rejects_invalid_workspace_and_trailing_arguments() {
        let error = parse_request(
            ["dispatch", "workspace", "0"]
                .map(str::to_owned)
                .into_iter(),
        )
        .unwrap_err();
        assert_eq!(error, "workspace must be between 1 and 10, got 0");

        let error =
            parse_request(["snapshot", "unexpected"].map(str::to_owned).into_iter()).unwrap_err();
        assert_eq!(error, "snapshot does not accept argument: unexpected");

        let error = parse_request(
            ["dispatch", "close", "unexpected"]
                .map(str::to_owned)
                .into_iter(),
        )
        .unwrap_err();
        assert_eq!(error, "dispatch close does not accept argument: unexpected");
    }
    #[test]
    fn native_commands() {
        use knave_desktop_api::{ScreenshotDestination, ScreenshotMode};
        let parse = |line: &str| {
            parse_request(
                std::iter::once("dispatch")
                    .chain(line.split_whitespace())
                    .map(str::to_owned),
            )
        };
        for (line, command) in [
            (
                "screenshot region save",
                DesktopCommand::Screenshot {
                    mode: ScreenshotMode::Region,
                    destination: ScreenshotDestination::Save,
                },
            ),
            (
                "screenshot window clipboard",
                DesktopCommand::Screenshot {
                    mode: ScreenshotMode::Window,
                    destination: ScreenshotDestination::Clipboard,
                },
            ),
            (
                "move-to-workspace 2",
                DesktopCommand::MoveFocusedToWorkspace {
                    workspace: WorkspaceId(2),
                },
            ),
            (
                "resize-master -80",
                DesktopCommand::ResizeMaster { delta: -80 },
            ),
            ("toggle-overview", DesktopCommand::ToggleOverview),
            ("previous-workspace", DesktopCommand::PreviousWorkspace),
            ("next-workspace", DesktopCommand::NextWorkspace),
            (
                "move-to-next-monitor",
                DesktopCommand::MoveFocusedToNextMonitor,
            ),
            (
                "move-to-previous-monitor",
                DesktopCommand::MoveFocusedToPreviousMonitor,
            ),
            ("focus-next-monitor", DesktopCommand::FocusNextMonitor),
            (
                "focus-previous-monitor",
                DesktopCommand::FocusPreviousMonitor,
            ),
            ("last-workspace", DesktopCommand::LastWorkspace),
            ("reset-master", DesktopCommand::ResetMaster),
            ("reset-layout", DesktopCommand::ResetLayout),
            ("promote-master", DesktopCommand::PromoteMaster),
            (
                "set-master-position left",
                DesktopCommand::SetMasterPosition {
                    position: MasterPosition::Left,
                },
            ),
            (
                "set-master-position right",
                DesktopCommand::SetMasterPosition {
                    position: MasterPosition::Right,
                },
            ),
            (
                "set-master-position top",
                DesktopCommand::SetMasterPosition {
                    position: MasterPosition::Top,
                },
            ),
            (
                "set-master-position bottom",
                DesktopCommand::SetMasterPosition {
                    position: MasterPosition::Bottom,
                },
            ),
            (
                "cycle-master-position next",
                DesktopCommand::CycleMasterPosition {
                    direction: FocusCycleDirection::Next,
                },
            ),
            (
                "cycle-master-position previous",
                DesktopCommand::CycleMasterPosition {
                    direction: FocusCycleDirection::Previous,
                },
            ),
            (
                "focus-next",
                DesktopCommand::FocusCycle {
                    direction: FocusCycleDirection::Next,
                },
            ),
            (
                "focus-previous",
                DesktopCommand::FocusCycle {
                    direction: FocusCycleDirection::Previous,
                },
            ),
            (
                "focus-left",
                DesktopCommand::FocusDirection {
                    direction: CardinalDirection::Left,
                },
            ),
            (
                "focus-right",
                DesktopCommand::FocusDirection {
                    direction: CardinalDirection::Right,
                },
            ),
            (
                "focus-up",
                DesktopCommand::FocusDirection {
                    direction: CardinalDirection::Up,
                },
            ),
            (
                "focus-down",
                DesktopCommand::FocusDirection {
                    direction: CardinalDirection::Down,
                },
            ),
            (
                "move-left",
                DesktopCommand::MoveDirection {
                    direction: CardinalDirection::Left,
                },
            ),
            (
                "move-right",
                DesktopCommand::MoveDirection {
                    direction: CardinalDirection::Right,
                },
            ),
            (
                "move-up",
                DesktopCommand::MoveDirection {
                    direction: CardinalDirection::Up,
                },
            ),
            (
                "move-down",
                DesktopCommand::MoveDirection {
                    direction: CardinalDirection::Down,
                },
            ),
        ] {
            assert_eq!(parse(line).unwrap(), DesktopRequest::Dispatch(command));
            assert!(parse(&format!("{line} extra")).is_err());
        }
        assert_eq!(
            parse("cycle-master-position").unwrap(),
            DesktopRequest::Dispatch(DesktopCommand::CycleMasterPosition {
                direction: FocusCycleDirection::Next,
            })
        );
        for line in [
            "screenshot bad save",
            "screenshot region bad",
            "screenshot output",
            "move-to-workspace 0",
            "move-to-workspace 11",
            "resize-master",
            "resize-master 0",
            "resize-master 81",
            "resize-master -81",
            "resize-master abc",
            "set-master-position",
            "set-master-position center",
            "cycle-master-position sideways",
        ] {
            assert!(parse(line).is_err());
        }
    }
}
