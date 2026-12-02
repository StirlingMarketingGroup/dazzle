//! Dazzle answers as the UPS Thermal Printing app's local server, so ups.com
//! prints a thermal label through Dazzle with no UPS app installed.
//!
//! 1. ups.com opens a pop-up on `/listPrinters`, and gives it 2 seconds to speak.
//! 2. The page in the pop-up (`ups_label_window.html`) asks the ups.com window for a ZPL label.
//! 3. ups.com answers with one message per label: the label's bytes in base64.
//! 4. The page posts each one to `/print`.
//! 5. `/print` prints it and answers with one status line.
//! 6. The page posts that line back to ups.com, which only logs it.
//!
//! The app's side comes from a third party's reading of version 3.0.0 of the app
//! (`research/PROTOCOL.md` in github.com/Mercatek/ups-thermal-bridge-mac). The
//! ups.com side comes from the script of ups.com's own label page.

use crate::server;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{Html, Response},
    routing::{get, post},
    Router,
};
use base64::Engine;
use std::sync::Arc;

pub const PORT: u16 = 4349;

/// The version of the UPS Thermal Printing app that Dazzle answers as.
const APP_VERSION: &str = "3.0.0";

pub fn router(state: Arc<crate::AppState>) -> Router {
    Router::new()
        .route("/listPrinters", get(label_window))
        .route("/print", post(print))
        .route("/ping", get(|| async { "OK" }))
        // A standby Dazzle tells a Dazzle on this port from UPS's own app by this route
        // (`server::another_dazzle_answers`).
        .route("/status", get(server::status_handler))
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024))
        .layer(middleware::from_fn(require_loopback_host))
        .with_state(state)
}

/// The UPS app refuses a request whose host is not loopback. The same check
/// stops a web page that points its own domain name at 127.0.0.1 from reaching this server.
async fn require_loopback_host(
    request: axum::extract::Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let host = request
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if is_loopback_host(host) {
        Ok(next.run(request).await)
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

fn is_loopback_host(host: &str) -> bool {
    let name = host.split(':').next().unwrap_or(host);
    name == "127.0.0.1" || name == "localhost"
}

async fn label_window() -> Html<&'static str> {
    log::info!("ups.com opened the label window");
    Html(include_str!("ups_label_window.html"))
}

/// The one-line answer of the app's /print. The page posts it back to ups.com.
fn result_line(status: &str, printer: &str, cause: &str) -> String {
    format!(
        "status={status}&name={printer}&target=HttpApp&version={APP_VERSION}&cause={}",
        cause.trim()
    )
}

async fn print(
    State(state): State<Arc<crate::AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    // A browser names the page that sent a POST, so a page on another site is
    // refused. A local program sends no Origin and may print, as it may on
    // Dazzle's own port.
    if let Some(origin) = headers.get(axum::http::header::ORIGIN) {
        if origin != format!("http://127.0.0.1:{PORT}").as_str()
            && origin != format!("http://localhost:{PORT}").as_str()
        {
            return (
                StatusCode::FORBIDDEN,
                result_line("Error", "", "Origin not allowed"),
            );
        }
    }

    let data = match label_bytes(&body) {
        Ok(data) => data,
        Err(cause) => return (StatusCode::OK, result_line("Error", "", &cause)),
    };

    // The label goes to the printer Dazzle uses. The body's printerName is ignored.
    let printer = match server::chosen_printer(&state).await {
        Ok(Some(name)) => name,
        Ok(None) => return (StatusCode::OK, result_line("Error", "", "No printer found")),
        Err(error) => return (StatusCode::OK, result_line("Error", "", &error)),
    };

    let job = server::run_print_job(&state, printer, data).await;
    if matches!(job.status, server::JobStatus::Failed) {
        let cause = job.error.unwrap_or_default();
        return (StatusCode::OK, result_line("FAILED", &job.printer, &cause));
    }
    (StatusCode::OK, result_line("OK", &job.printer, ""))
}

/// The label from the body of the app's /print: the `labelBytes` field, in base64.
///
/// The page joins the body by hand, as the app's page does, so this is not a
/// form body to decode: a `+` in the base64 is a `+`, never a space.
fn label_bytes(body: &[u8]) -> Result<Vec<u8>, String> {
    let value = body
        .split(|byte| *byte == b'&')
        .find_map(|part| part.strip_prefix(b"labelBytes="))
        .ok_or("No labelBytes in the request")?;
    let data = base64::engine::general_purpose::STANDARD
        .decode(value)
        .map_err(|e| format!("Invalid base64: {e}"))?;
    if data.is_empty() {
        return Err("Empty label".to_string());
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_bytes_reads_base64_that_holds_plus_and_slash() {
        assert_eq!(
            label_bytes(b"labelBytes=+//+").unwrap(),
            vec![0xfb, 0xff, 0xfe]
        );
    }

    #[test]
    fn label_bytes_reads_a_zpl_string_whose_base64_ends_in_padding() {
        let zpl = b"^XA^FDHi^FS^XZ";
        let encoded = base64::engine::general_purpose::STANDARD.encode(zpl);
        assert!(encoded.ends_with('='), "{encoded}");
        let body = format!("labelBytes={encoded}");
        assert_eq!(label_bytes(body.as_bytes()).unwrap(), zpl);
    }

    #[test]
    fn label_bytes_reads_the_field_after_printer_name() {
        assert_eq!(
            label_bytes(b"printerName=Zebra&labelBytes=+//+").unwrap(),
            vec![0xfb, 0xff, 0xfe]
        );
    }

    #[test]
    fn label_bytes_rejects_a_body_with_no_field() {
        assert_eq!(
            label_bytes(b"printerName=Zebra").unwrap_err(),
            "No labelBytes in the request"
        );
    }

    #[test]
    fn label_bytes_rejects_invalid_base64() {
        let error = label_bytes(b"labelBytes=!!!!").unwrap_err();
        assert!(error.starts_with("Invalid base64: "), "{error}");
    }

    #[test]
    fn label_bytes_rejects_an_empty_value() {
        assert_eq!(label_bytes(b"labelBytes=").unwrap_err(), "Empty label");
    }

    #[test]
    fn is_loopback_host_allows_loopback_with_or_without_a_port() {
        assert!(is_loopback_host("127.0.0.1:4349"));
        assert!(is_loopback_host("localhost:4349"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("localhost"));
        assert!(!is_loopback_host("evil.com:4349"));
        assert!(!is_loopback_host("127.0.0.1.evil.com"));
        assert!(!is_loopback_host(""));
    }

    #[test]
    fn result_line_is_the_app_answer() {
        assert_eq!(
            result_line("OK", "Zebra ZD420", ""),
            "status=OK&name=Zebra ZD420&target=HttpApp&version=3.0.0&cause="
        );
    }

    #[test]
    fn result_line_trims_a_trailing_newline_from_the_cause() {
        assert_eq!(
            result_line("FAILED", "Zebra ZD420", "paper out\n"),
            "status=FAILED&name=Zebra ZD420&target=HttpApp&version=3.0.0&cause=paper out"
        );
    }
}
