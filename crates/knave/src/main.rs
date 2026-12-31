use std::process::ExitCode;

use knave_config::ConfigDocument;

fn usage() -> &'static str {
    "usage:
  knave version
  knave session start|check
  knave config path|init|check|migrate|print
  knave update [--check]
  knave lock
  knave reload
  knave snapshot|windows|workspaces|devices|keybinds|watch|active-window|active-workspace|desktop-version
  knave dispatch <command> [args...]"
}

// These modes are private launch contracts between components of this build.
fn internal(args: &[String]) -> Result<(), String> {
    match args.split_first() {
        Some((mode, args)) => match mode.as_str() {
            "compositor" => villain::run(args.iter().cloned()).map_err(|e| e.to_string()),
            "shell" => knave_shell::entrypoint::run(args),
            "notifications-service" if args.is_empty() => {
                knave_session::notifications::run_default()
            }
            "charge-limit" if args.len() == 2 => knave_session::quick_settings::charge_helper(
                &args[0],
                args[1].parse().map_err(|_| "invalid charge limit")?,
            ),
            _ => Err("invalid internal process mode or arguments".into()),
        },
        None => Err("missing internal process mode".into()),
    }
}

/// Load the canonical configuration and validate the compositor's use of it.
fn checked_config() -> Result<ConfigDocument, String> {
    let load = || ConfigDocument::at_default_path().map_err(|e| e.to_string());
    villain::check_config(load()?)?;
    load()
}

fn run(args: &[String]) -> Result<(), String> {
    let Some((command, rest)) = args.split_first() else {
        return Err(usage().into());
    };
    match (command.as_str(), rest) {
        ("--help" | "-h", []) => println!("{}", usage()),
        ("version", []) => println!("knave {}", env!("CARGO_PKG_VERSION")),
        ("lock", []) if std::env::var_os("WAYLAND_SOCKET").as_deref() == Some("0".as_ref()) => {
            return knave_shell::lock::run();
        }
        ("lock", []) => return knavectl::run(&["dispatch".into(), "lock".into()]),
        ("--internal", args) => return internal(args),
        ("session", [action]) => match action.as_str() {
            "start" => knave_session::run_default(villain::direct_device_for_backend)
                .map_err(|error| error.to_string())?,
            "check" => {
                let document = checked_config()?;
                println!(
                    "valid {} (backend {:?}, executable {})",
                    document.path().display(),
                    document.config().session.backend,
                    std::env::current_exe()
                        .map_err(|e| e.to_string())?
                        .display()
                );
            }
            _ => return Err(usage().into()),
        },
        ("update", []) => println!(
            "{}",
            knave_session::updates::update().map_err(|e| e.to_string())?
        ),
        ("update", [flag]) if flag == "--check" => println!(
            "{}",
            knave_session::updates::check_report().map_err(|e| e.to_string())?
        ),
        ("config", [action]) => match action.as_str() {
            "path" => println!(
                "{}",
                ConfigDocument::default_path()
                    .map_err(|e| e.to_string())?
                    .display()
            ),
            "init" => {
                let path = ConfigDocument::init().map_err(|e| e.to_string())?;
                println!("created {}", path.display());
            }
            "check" => {
                let document = checked_config()?;
                println!("valid {}", document.path().display());
            }
            "migrate" => {
                let files = ConfigDocument::migrate().map_err(|e| e.to_string())?;
                if files.is_empty() {
                    println!("configuration is up to date");
                }
                let mut failures = Vec::new();
                for file in files {
                    match file {
                        Ok(file) => println!(
                            "updated {}: {}",
                            file.path.display(),
                            file.changes.join("; ")
                        ),
                        Err(error) => failures.push(error.to_string()),
                    }
                }
                if !failures.is_empty() {
                    return Err(failures.join("\n"));
                }
            }
            "print" => print!(
                "{}",
                ConfigDocument::at_default_path()
                    .map_err(|e| e.to_string())?
                    .source()
            ),
            _ => return Err(usage().into()),
        },
        (
            "reload" | "snapshot" | "windows" | "workspaces" | "devices" | "keybinds" | "watch"
            | "active-window" | "active-workspace" | "desktop-version" | "dispatch",
            _,
        ) => return knavectl::run(args),
        _ => return Err(usage().into()),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(&std::env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("knave: {error}");
            ExitCode::FAILURE
        }
    }
}
