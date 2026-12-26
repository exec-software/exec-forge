// Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
//! Command-line entry point for the Forge library.

fn main() -> std::process::ExitCode {
    match exec_forge::cli::run() {
        Ok(code) => code.into(),
        Err(error) => {
            if std::env::args_os().any(|arg| arg == "--json") {
                eprintln!("{}", serde_json::json!({"error":error.to_string()}));
            } else {
                eprintln!("exec-forge: {error:#}");
            }
            std::process::ExitCode::FAILURE
        }
    }
}
