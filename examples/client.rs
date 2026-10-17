use neorest::{
    client::{Client, Options},
    json,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = Client::connect(
        &std::env::var("NEOREST_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into()),
        Options::default(),
    )
    .await?;
    println!("{}", client.get("/ping").await?);
    let mut events = client.events();
    client.subscribe("/messages").await?;
    let sender = Client::connect(
        &std::env::var("NEOREST_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into()),
        Options::default(),
    )
    .await?;
    sender
        .post("/messages", json!({"text":"hello from Rust"}))
        .await?;
    println!("{:?}", events.recv().await?);
    Ok(())
}
