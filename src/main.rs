use std::process::ExitCode;

fn main() -> ExitCode {
    if let Some(dir) = std::env::var_os("OWL_SANDBOX")
        && owl::env::Env::sandbox_root(std::path::Path::new(&dir)).is_none()
    {
        eprintln!("OWL_SANDBOX requires an existing absolute test directory without links");
        return ExitCode::from(2);
    }
    owl::fsutil::keep_access_times();
    owl::fsutil::allow_many_open_files();
    let Ok(args) = std::env::args_os()
        .skip(1)
        .map(std::ffi::OsString::into_string)
        .collect::<Result<Vec<_>, _>>()
    else {
        // Paths in a plan and its journal must round-trip without replacement characters.
        let message = "An argument is not valid UTF-8";
        if std::env::args_os().skip(1).any(|a| a == "--json") {
            println!("{}", serde_json::json!({"error": message}));
        } else {
            eprintln!("{message}");
        }
        return ExitCode::from(2);
    };
    // Finder and state restoration may pass arguments that start with a dash.
    let gui = match args.first() {
        None => true,
        Some(a) => a.starts_with("-psn") || a.starts_with("-NS") || a.starts_with("-Apple"),
    };
    let code = if gui {
        owl::ui::run()
    } else {
        owl::cli::run(&args)
    };
    ExitCode::from(code)
}
