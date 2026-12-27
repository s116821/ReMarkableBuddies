//! Independent recognition of an unchanged pair, never a recovery command.
fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    if let Ok(result) =
        remarkable_reader_buddy::workflow::resident_supervisor::service::vendor::rm1::handoff::run()
    {
        println!("{result}");
        return std::process::ExitCode::SUCCESS;
    }
    eprintln!("RM1 service handoff unavailable");
    std::process::ExitCode::FAILURE
}
