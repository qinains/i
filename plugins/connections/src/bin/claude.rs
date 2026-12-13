#[tokio::main]
async fn main() {
    if let Err(error) = i_chatgpt::run(true).await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
