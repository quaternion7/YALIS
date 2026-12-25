use std::io;
use yalis_windows_input::{NativeEvent, NativeSink};

#[derive(Default)]
struct Model {
    downs: u64,
    ups: u64,
}
impl NativeSink for Model {
    fn emit(&mut self, events: &[NativeEvent]) -> io::Result<()> {
        for event in events {
            match event {
                NativeEvent::Key { down: true, .. } | NativeEvent::Button { down: true, .. } => {
                    self.downs += 1
                }
                NativeEvent::Key { down: false, .. } | NativeEvent::Button { down: false, .. } => {
                    self.ups += 1
                }
                _ => {}
            }
        }
        Ok(())
    }
}
impl Drop for Model {
    fn drop(&mut self) {
        eprintln!(
            r#"{{"model_only":true,"downs":{},"ups":{}}}"#,
            self.downs, self.ups
        );
    }
}

fn run() -> yalis_service::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty() || args == ["--info"] {
        println!(
            r#"{{"component":"yalis-windows-session","creates_input":false,"installs_service":false,"native_acceptance":false}}"#
        );
        return Ok(());
    }
    if let [flag, path] = args.as_slice()
        && flag == "--initialize"
    {
        let directory = std::path::Path::new(path);
        yalis_service::prepare_pilot_identity(directory)?;
        yalis_service::Settings::initial(yalis_service::ConfiguredRole::Client)
            .save(&directory.join("settings.toml"))?;
        return Ok(());
    }
    if args == ["--guard-model", "--inherited-stdio"]
        || (args.len() == 4
            && args[0] == "--guard-model"
            && args[1] == "--inherited-stdio"
            && args[2] == "--cleanup-id")
    {
        if args.len() == 4 {
            yalis_windows_session::cleanup::set_context(&args[3])?;
        }
        yalis_windows_session::run_guard(Model::default(), true)?;
        return Ok(());
    }
    #[cfg(windows)]
    {
        if args == ["--guard-native", "--inherited-stdio"]
            || (args.len() == 4
                && args[0] == "--guard-native"
                && args[1] == "--inherited-stdio"
                && args[2] == "--cleanup-id")
        {
            yalis_windows_session::native::validate_private_stdio()?;
            yalis_windows_session::native::validate_input_desktop()?;
            if args.len() == 4 {
                yalis_windows_session::cleanup::set_context(&args[3])?;
            }
            yalis_windows_session::run_guard(yalis_windows_input::Win32Sink, false)?;
            return Ok(());
        }
        if args == ["--native-client", "--inherited-stdio"] {
            return yalis_windows_session::native::run_destination_proxy().map_err(Into::into);
        }
        if args == ["--service"] || args == ["--service", "--application"] {
            return yalis_windows_session::native::run_service().map_err(Into::into);
        }
        if args == ["--prove-api-repeat", "--interactive"] {
            return yalis_windows_session::native::prove_api_repeat().map_err(Into::into);
        }
        if args == ["--prove-source-capture", "--interactive"] {
            return yalis_windows_session::native::prove_source_capture().map_err(Into::into);
        }
        // The helper owns argument validation. Do not duplicate its grammar
        // here: changing private launch arguments must not silently skip it.
        if args.first().is_some_and(|arg| arg == "--session-helper") {
            return yalis_windows_session::native::run_session_helper().map_err(Into::into);
        }
    }
    Err(
        "Use --info. Internal helper modes require private inherited IPC; --service requires SCM."
            .into(),
    )
}
fn main() {
    if yalis_build_info::print_if_requested(env!("CARGO_BIN_NAME")) {
        return;
    }
    if let Err(error) = run() {
        #[cfg(windows)]
        {
            // These children have no console. Preserve their startup failure in
            // the protected package, without logging input or IPC payloads.
            let filename = match std::env::args().nth(1).as_deref() {
                Some("--session-helper") => Some("session-error.log"),
                Some("--guard-native") => Some("guardian-error.log"),
                _ => None,
            };
            if let Some(filename) = filename
                && let Ok(executable) = std::env::current_exe()
                && let Ok(directory) = yalis_windows_session::cleanup::helper_directory(&executable)
            {
                if directory.is_dir() {
                    let _ = std::fs::write(directory.join(filename), format!("{error}\n"));
                    if filename == "session-error.log" {
                        let record = serde_json::json!({
                            "process_id": std::process::id(),
                            "cause": error.to_string(),
                        });
                        let _ = std::fs::write(
                            directory.join("session-failure.json"),
                            format!("{record}\n"),
                        );
                    }
                }
            }
        }
        eprintln!("YALIS session helper stopped: {error}");
        std::process::exit(2);
    }
}
