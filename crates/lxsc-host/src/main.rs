use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    match lxsc_host::entrypoint().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("宿主运行失败：{error:#}");
            ExitCode::FAILURE
        }
    }
}
