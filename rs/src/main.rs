#[tokio::main]
async fn main() -> anyhow::Result<()> {
    moq_file::cli::run().await
}
