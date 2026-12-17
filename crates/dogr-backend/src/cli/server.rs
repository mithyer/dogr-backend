//! `dgrn server …`: starting, stopping and restarting the core.

use super::*;

#[derive(Subcommand)]
pub(super) enum ServerCmd {
    /// Start a stopped core using this shell's environment.
    Start,
    Stop,
    Status,
    /// Restart the core with its existing environment. Running programs stay alive.
    ///
    /// If the core is stopped, it starts with the platform's default environment.
    /// Use --fresh to take this shell's environment.
    Restart {
        /// Take this shell's environment for new terminals; run from a terminal outside dgrn.
        #[arg(long)]
        fresh: bool,
    },
}

/// The lines `dgrn server status` adds while macOS has a question about a protected folder waiting, from the status
/// result's `folder_access`. None when nothing waits (or the core is not on macOS).
/// TEST: cli/tests.rs[status_names_the_folders_macos_is_asking_about]
pub(super) fn access_note(status: &Value) -> Option<String> {
    let access = status.get("folder_access")?;
    let folders: Vec<&str> = access["asking"]
        .as_array()?
        .iter()
        .map(|q| match q["folder"].as_str().unwrap_or("") {
            "desktop" => "Desktop",
            "documents" => "Documents",
            "downloads" => "Downloads",
            "network_volumes" => "network volumes",
            "removable_volumes" => "removable volumes",
            other => other,
        })
        .collect();
    if folders.is_empty() {
        return None;
    }
    Some(format!(
        "macOS is asking whether Dogr Backend may use: {}.\nTo stop these questions, add {} under System Settings, \
         Privacy & Security, Full Disk Access.",
        folders.join(", "),
        access["app"].as_str().unwrap_or("Dogr Backend.app"),
    ))
}

pub(super) fn restart(paths: &Paths, fresh: bool) -> Result<(), RpcError> {
    if fresh && std::env::var_os("DGRN_TERMINAL_ID").is_some() {
        eprintln!(
            "dgrn: this shell carries dgrn's environment; run --fresh from a terminal outside dgrn or unset unwanted variables first"
        );
    }
    let environment: std::collections::BTreeMap<_, _> =
        crate::platform::utf8_vars().filter(|(k, _)| !k.starts_with('=')).collect();
    let Some(stream) = client::connect_existing(paths) else {
        if fresh {
            crate::restart::prepare_start(paths, environment).map_err(|e| {
                RpcError::new(
                    "unavailable",
                    e.to_string(),
                    "retry dgrn server restart --fresh once the core is running",
                )
            })?;
        }
        return Ok(());
    };
    let params = if fresh {
        let hello = client::call(&stream, "hello", json!({}))?;
        if !hello["features"].as_array().is_some_and(|f| f.contains(&json!("restart_environment"))) {
            return Err(RpcError::new(
                "refused",
                "--fresh needs a newer running core",
                "run dgrn update, then retry dgrn server restart --fresh",
            ));
        }
        json!({"environment": environment})
    } else {
        json!({})
    };
    client::call(&stream, "server.restart", params)?;
    wait_closed(&stream);
    Ok(())
}

/// Stops the core and returns once it has exited (its connection closes).
pub(super) fn stop(paths: &Paths) -> Result<Out, RpcError> {
    let Some(stream) = client::connect_existing(paths) else {
        crate::restart::discard_if_stopped(paths);
        return Ok(Out { json: json!({"stopped": false}), human: "no core running".into() });
    };
    let r = client::call(&stream, "server.stop", json!({}))?;
    wait_closed(&stream);
    Ok(Out { json: r, human: "core stopped".into() })
}

/// The core closes every connection when its process exits.
pub(super) fn wait_closed(stream: &crate::platform::Stream) {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(30))).ok();
    let _ = (&*stream).read_to_end(&mut Vec::new());
}
