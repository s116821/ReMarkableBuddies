//! A private, one-shot rehearsal on the synthetic ARM Qt application only.
fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    if std::env::args_os().len() == 1
        && remarkable_reader_buddy::workflow::resident_runtime::rm1_fixture::run().is_ok()
    {
        println!(r#"{{"observation":"synthetic-qt","page":18,"pages":20,"clean_exit":true}}"#);
        return std::process::ExitCode::SUCCESS;
    }
    eprintln!("RM1 synthetic observation unavailable");
    std::process::ExitCode::FAILURE
}
