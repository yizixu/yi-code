use clap::Parser;
use std::io::Write;
use yi_engine::{
    acp,
    cli::{self, Arguments, Command, Session, background},
    headless,
};

fn main() -> std::process::ExitCode {
    yi_engine::i18n::init_from_data_dir(&cli::default_data_dir());
    if background::is_mcp_worker() {
        return finish(cli::mcp::run(cli::default_data_dir()));
    }
    if let Some(id) = acp::worker::worker_id() {
        return finish(acp::worker::run(id));
    }
    if background::is_host() {
        return serve(cli::default_data_dir());
    }
    let args = Arguments::parse();
    if matches!(args.command, Command::Serve) {
        return serve(args.data_dir.unwrap_or_else(cli::default_data_dir));
    }
    if matches!(args.command, Command::Mcp) {
        return finish(cli::mcp::run(
            args.data_dir.unwrap_or_else(cli::default_data_dir),
        ));
    }
    if let Command::Session {
        action: action @ (Session::Watch { .. } | Session::WatchList { .. }),
    } = args.command
    {
        let dir = args.data_dir.unwrap_or_else(cli::default_data_dir);
        let mut out = std::io::stdout().lock();
        return match cli::watch(&dir, action, |snapshot| {
            writeln!(out, "{{\"ok\":true,\"result\":{snapshot}}}")?;
            out.flush()?;
            Ok(())
        }) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                let line = cli::error_response(&error);
                let _ = writeln!(out, "{line}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    let result = if matches!(args.command, Command::Whoami) {
        Ok(cli::identity())
    } else {
        cli::call(args.data_dir.as_deref(), args.command)
    };
    match result {
        Ok(result) => {
            if args.json {
                println!("{}", serde_json::json!({"ok": true, "result": result}));
            } else {
                println!("{}", serde_json::to_string_pretty(&result).unwrap());
            }
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            if args.json {
                println!("{}", cli::error_response(&error));
            } else {
                eprintln!("yi: {error:#}");
            }
            std::process::ExitCode::FAILURE
        }
    }
}

fn serve(dir: std::path::PathBuf) -> std::process::ExitCode {
    #[cfg(target_os = "macos")]
    yi_engine::command::load_login_path();
    finish(headless::run(dir))
}

fn finish(result: anyhow::Result<()>) -> std::process::ExitCode {
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("yi: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
