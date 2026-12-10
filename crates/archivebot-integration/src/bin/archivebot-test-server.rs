//! Serves an endless (well, 1000-deep) crawlable test site.

use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use clap::Parser;

#[derive(Parser)]
struct Opts {
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    #[arg(long, default_value_t = 8866)]
    port: u16,
}

async fn handle(req: Request) -> Response {
    match archivebot_integration::route(req.uri().path()) {
        Some(body) => Html(body).into_response(),
        None if req.uri().path() == "/" => {
            Html(archivebot_integration::page("root", 0)).into_response()
        }
        None => (StatusCode::NOT_FOUND, "").into_response(),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let opts = Opts::parse();
    let listener = tokio::net::TcpListener::bind((opts.host.as_str(), opts.port)).await?;
    println!("Test site on http://{}", listener.local_addr()?);
    axum::serve(listener, axum::Router::new().fallback(handle)).await?;
    Ok(())
}
