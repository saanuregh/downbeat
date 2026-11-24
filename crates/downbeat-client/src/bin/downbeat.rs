//! `downbeat call`: signs one control-API request, sends it and prints the answer.

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let (mut stdout, mut stderr) = (std::io::stdout().lock(), std::io::stderr().lock());
    downbeat_client::cli::run(std::env::args_os().collect(), &mut stdout, &mut stderr).await
}
