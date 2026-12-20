use std::process::ExitCode;

const USAGE: &str = "usage: pinax --version";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    if let (Some("--version" | "-V"), None) = (args.next().as_deref(), args.next()) {
        println!("pinax {}", env!("CARGO_PKG_VERSION"));
        ExitCode::SUCCESS
    } else {
        eprintln!("{USAGE}");
        ExitCode::from(2)
    }
}
