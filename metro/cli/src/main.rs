use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        None | Some("--version") | Some("-V") => {
            println!("metro {}", metro_core::VERSION);
            ExitCode::SUCCESS
        }
        Some(command) => {
            eprintln!("metro: scaffold only; command not implemented: {command}");
            ExitCode::from(2)
        }
    }
}
