//! The viewer's web pages.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::get;
use minijinja::{Environment, context};
use serde::Deserialize;
use serde_json::json;

use crate::database::Database;

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Database>,
    pub templates: Arc<Environment<'static>>,
    /// URL prefix, starting and ending with `/`.
    pub prefix: String,
}

pub fn templates() -> Environment<'static> {
    let mut env = Environment::new();
    for (name, src) in [
        ("base.html", include_str!("../templates/base.html")),
        ("index.html", include_str!("../templates/index.html")),
        ("audit.html", include_str!("../templates/audit.html")),
        ("stats.html", include_str!("../templates/stats.html")),
        ("domains.html", include_str!("../templates/domains.html")),
        ("domain.html", include_str!("../templates/domain.html")),
        ("items.html", include_str!("../templates/items.html")),
        ("item.html", include_str!("../templates/item.html")),
        ("jobs.html", include_str!("../templates/jobs.html")),
        ("job.html", include_str!("../templates/job.html")),
        (
            "cost_leaderboard.html",
            include_str!("../templates/cost_leaderboard.html"),
        ),
    ] {
        env.add_template(name, src).expect("viewer template");
    }
    env
}

pub fn router(state: AppState) -> Router {
    let p = state.prefix.clone();
    let routes = Router::new()
        .route("/", get(index))
        .route("/audit", get(audit))
        .route("/stats", get(stats))
        .route("/domains/", get(domains))
        .route("/domains/{char}", get(domains))
        .route("/domain/{domain}", get(domain))
        .route("/items/", get(items))
        .route("/item/{id}", get(item))
        .route("/jobs/", get(jobs))
        .route("/jobs/{char}", get(jobs))
        .route("/job/{id}", get(job))
        .route("/costs", get(costs))
        .route("/api/v1/search.json", get(api_search))
        .with_state(state);
    if p == "/" {
        routes
    } else {
        Router::new().nest(p.trim_end_matches('/'), routes)
    }
}

pub struct AppError(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for AppError {
    fn from(e: E) -> Self {
        AppError(e.into())
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        tracing::error!("request failed: {:#}", self.0);
        (StatusCode::INTERNAL_SERVER_ERROR, Html("<html><title>500: Internal Server Error</title><body>500: Internal Server Error</body></html>")).into_response()
    }
}

type Page = Result<Response, AppError>;

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Html("<html><title>404: Not Found</title><body>404: Not Found</body></html>"),
    )
        .into_response()
}

fn render(state: &AppState, name: &str, ctx: minijinja::Value) -> Page {
    // The prefix comes from the command line, not from users.
    let ctx =
        context! { prefix => minijinja::Value::from_safe_string(state.prefix.clone()), ..ctx };
    Ok(Html(state.templates.get_template(name)?.render(ctx)?).into_response())
}

/// Path arguments must be word characters (and, for some, `.`, `%`, `-`).
fn valid(s: &str, extra: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || extra.contains(c))
}

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T, AppError> {
    Ok(tokio::task::spawn_blocking(f).await??)
}

async fn index(State(s): State<AppState>, Query(q): Query<SearchQuery>) -> Page {
    let query = q.q.filter(|q| !q.is_empty());
    let results = match query.clone() {
        Some(query) => {
            let db = s.db.clone();
            blocking(move || db.search(&query)).await?
        }
        None => Vec::new(),
    };
    render(
        &s,
        "index.html",
        context! { q => query, search_results => minijinja::value::Serde(&results) },
    )
}

async fn api_search(State(s): State<AppState>, Query(q): Query<SearchQuery>) -> Page {
    let results = match q.q.filter(|q| !q.is_empty()) {
        Some(query) => {
            let db = s.db.clone();
            blocking(move || db.search(&query)).await?
        }
        None => Vec::new(),
    };
    Ok(Json(json!({ "results": results })).into_response())
}

async fn items(State(s): State<AppState>) -> Page {
    let db = s.db.clone();
    let identifiers = blocking(move || db.get_all_item_names()).await?;
    render(&s, "items.html", context! { identifiers })
}

async fn item(State(s): State<AppState>, Path(id): Path<String>) -> Page {
    if !valid(&id, "-") {
        return Ok(not_found());
    }
    let db = s.db.clone();
    let lookup = id.clone();
    let rows = blocking(move || db.get_item_files(&lookup)).await?;
    render(&s, "item.html", context! { identifier => id, rows })
}

async fn jobs(State(s): State<AppState>, char: Option<Path<String>>) -> Page {
    let c = char.map(|Path(c)| c).unwrap_or_default();
    if c.chars().count() > 1 || (!c.is_empty() && !valid(&c, "")) {
        return Ok(not_found());
    }
    let prefix = if c.is_empty() { "0".to_string() } else { c };
    let db = s.db.clone();
    let rows = blocking(move || db.get_all_jobs_starting_with(&prefix)).await?;
    render(&s, "jobs.html", context! { rows })
}

async fn job(State(s): State<AppState>, Path(id): Path<String>) -> Page {
    if !valid(&id, "-") {
        return Ok(not_found());
    }
    let db = s.db.clone();
    let (rows, url) = blocking(move || Ok((db.get_job_files(&id)?, db.get_job_url(&id)?))).await?;
    if rows.is_empty() {
        return Ok(not_found());
    }
    render(&s, "job.html", context! { rows, url })
}

async fn domains(State(s): State<AppState>, char: Option<Path<String>>) -> Page {
    let c = char.map(|Path(c)| c).unwrap_or_default();
    if c.chars().count() > 1 || (!c.is_empty() && !valid(&c, "")) {
        return Ok(not_found());
    }
    let prefix = if c.is_empty() { "0".to_string() } else { c };
    let db = s.db.clone();
    let domains = blocking(move || db.get_all_domains_starting_with(&prefix)).await?;
    render(&s, "domains.html", context! { domains })
}

async fn domain(State(s): State<AppState>, Path(domain): Path<String>) -> Page {
    if !valid(&domain, ".%- ") {
        return Ok(not_found());
    }
    let db = s.db.clone();
    let rows = blocking(move || db.get_jobs_by_domain(&domain)).await?;
    if rows.is_empty() {
        return Ok(not_found());
    }
    render(&s, "domain.html", context! { rows })
}

async fn audit(State(s): State<AppState>) -> Page {
    let db = s.db.clone();
    let (no_json_items, no_warc_items) =
        blocking(move || Ok((db.get_no_json_jobs()?, db.get_no_warc_jobs()?))).await?;
    render(&s, "audit.html", context! { no_json_items, no_warc_items })
}

#[derive(serde::Serialize)]
struct StatRow {
    year: i32,
    month0: u32,
    day: u32,
    size_mib: f64,
    total_mib: f64,
}

async fn stats(State(s): State<AppState>) -> Page {
    use chrono::Datelike;
    let db = s.db.clone();
    let daily = blocking(move || db.get_daily_stats()).await?;
    let mut total = 0i64;
    let rows: Vec<StatRow> = daily
        .into_iter()
        .map(|(date, size)| {
            total += size;
            StatRow {
                year: date.year(),
                month0: date.month0(),
                day: date.day(),
                size_mib: size as f64 / 1024f64.powi(2),
                total_mib: total as f64 / 1024f64.powi(2),
            }
        })
        .collect();
    render(
        &s,
        "stats.html",
        context! { daily_stats => minijinja::value::Serde(&rows) },
    )
}

/// Formats an integer with thousands separators, like `'{:,}'`.
pub fn thousands(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// Formats a number with two decimals and thousands separators, like
/// `'{:,.2f}'`.
pub fn thousands_2f(x: f64) -> String {
    let s = format!("{:.2}", x.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
    let sign = if x < 0.0 && s != "0.00" { "-" } else { "" };
    format!("{sign}{}.{frac}", thousands(int.parse().unwrap_or(0)))
}

async fn costs(State(s): State<AppState>) -> Page {
    let db = s.db.clone();
    let rows = blocking(move || db.get_cost_leaderboard()).await?;
    let results: Vec<(Option<String>, String, String)> = rows
        .into_iter()
        .map(|(who, size)| {
            (
                who,
                thousands(size),
                thousands_2f(size as f64 / 1_099_511_627_776.0 * 2000.0),
            )
        })
        .collect();
    render(&s, "cost_leaderboard.html", context! { results })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_format_like_python() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(thousands_2f(1234.5), "1,234.50");
        assert_eq!(thousands_2f(0.004), "0.00");
    }

    #[test]
    fn templates_render() {
        let env = templates();
        let html = env
            .get_template("index.html")
            .unwrap()
            .render(context! {
                prefix => minijinja::Value::from_safe_string("/viewer/".into()),
                q => "example",
                search_results => minijinja::value::Serde(vec![crate::database::SearchResult {
                    result_type: "domain",
                    job_id: "abcde".into(),
                    domain: "a b.com".into(),
                    url: None,
                }]),
            })
            .unwrap();
        assert!(
            html.contains(r#"<a href="/viewer/domain/a%20b.com">a b.com</a>"#),
            "{html}"
        );
        assert!(html.contains(r#"<a href="/viewer/items/">Items</a>"#));
        assert!(html.contains("<title> Homepage  - ArchiveBot Viewer</title>"));
    }
}
