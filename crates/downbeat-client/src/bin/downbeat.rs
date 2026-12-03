//! `downbeat`: signed control-API requests and job starts from a shell.

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let (mut stdout, mut stderr) = (std::io::stdout().lock(), std::io::stderr().lock());
    downbeat_client::cli::run(std::env::args_os().collect(), &mut stdout, &mut stderr).await
}
