//! `DATABASE_URL=… cargo run -p bilibi-commerce-walkthrough`
#[tokio::main]
async fn main() -> bilibi_database::Result<()> {
    let url = std::env::var("DATABASE_URL").map_err(|_| bilibi_database::Error::Invalid)?;
    match std::env::args().nth(1).as_deref() {
        None => bilibi_commerce_walkthrough::run(&url).await,
        Some("--counter-only") => bilibi_commerce_walkthrough::run_scenarios(&url, true).await,
        _ => Err(bilibi_database::Error::Invalid),
    }
}
