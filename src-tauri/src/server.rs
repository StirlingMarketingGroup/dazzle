use crate::printing;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Query, State},
    http::StatusCode,
    response::Json,
    routing::{get, post},
    Router,
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tauri::Emitter;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tower_http::cors::CorsLayer;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrintJob {
    pub id: String,
    pub printer: String,
    pub timestamp: u64,
    pub status: JobStatus,
    pub zpl_preview: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    /// Dazzle is handing the job to the system's print queue, or the job waits
    /// in that queue and nothing looks wrong.
    Printing,
    /// It printed. On Windows the print queue said so. On macOS and Linux `lp` took it.
    Completed,
    /// It is still in the Windows print queue, and the queue reports a problem or
    /// the job has waited too long (`STUCK_AFTER`). `error` holds the reason.
    /// It can still become `Completed` or `Failed`.
    Stuck,
    /// The print queue refused the job, or someone deleted it from the queue
    /// before it printed. `error` holds the reason.
    Failed,
}

/// Who answers on one loopback port. Loopback ports are shared by every
/// signed-in user, so only one Dazzle on the PC can serve that port.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum ServerStatus {
    Starting,
    /// This Dazzle owns the port.
    Serving,
    /// Another signed-in user's Dazzle owns the port. This one keeps trying and takes over when that one exits.
    Standby,
    /// No Dazzle serves print jobs on this port.
    Failed {
        error: String,
    },
}

#[derive(Deserialize)]
struct PrintQuery {
    printer: Option<String>,
    encoding: Option<String>,
}

#[derive(Serialize)]
struct PrintResponse {
    job_id: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct StatusResponse {
    status: String,
    version: String,
}

fn generate_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{nanos:x}")
}

fn now_secs() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The printer for a job that names none.
pub async fn chosen_printer(state: &Arc<crate::AppState>) -> Result<Option<String>, String> {
    let selected = state
        .config
        .read()
        .ok()
        .and_then(|config| config.selected_printer.clone());
    let choice = tokio::task::spawn_blocking(move || printing::choice(selected.as_deref()))
        .await
        .map_err(|e| format!("Task panicked: {e}"))??;
    Ok(choice.map(|printer| printer.name))
}

/// Send `data` to `printer` and record the job in the window's list.
/// The returned job is `Failed` with its error when the print queue refused it;
/// `Completed` when the system gives no job to follow; otherwise still `Printing`,
/// and a thread follows it in the print queue.
pub async fn run_print_job(
    state: &Arc<crate::AppState>,
    printer: String,
    data: Vec<u8>,
) -> PrintJob {
    let job_id = generate_id();
    let zpl_preview = String::from_utf8_lossy(&data[..data.len().min(200)]).to_string();

    let mut job = PrintJob {
        id: job_id,
        printer: printer.clone(),
        timestamp: now_secs(),
        status: JobStatus::Printing,
        zpl_preview: Some(zpl_preview),
        error: None,
    };

    {
        let mut jobs = state
            .print_jobs
            .write()
            .unwrap_or_else(|err| err.into_inner());
        jobs.insert(0, job.clone());
        jobs.truncate(100);
    }
    state.app_handle.emit("print-job", &job).ok();

    // Run blocking print operation off the async runtime
    let print_result = tokio::task::spawn_blocking(move || printing::send_raw(&printer, &data))
        .await
        .unwrap_or_else(|e| Err(format!("Print task panicked: {e}")));

    match print_result {
        Ok(None) => {
            job.status = JobStatus::Completed;
            store_job(state, &job);
        }
        Err(e) => {
            job.status = JobStatus::Failed;
            job.error = Some(e);
            store_job(state, &job);
        }
        Ok(Some(queued)) => {
            log::info!("Sent to the print queue of {}", job.printer);
            let state = state.clone();
            let job = job.clone();
            std::thread::spawn(move || follow_queued_job(state, job, queued));
        }
    }

    job
}

/// A job that has waited this long in the print queue shows as stuck.
const STUCK_AFTER: std::time::Duration = std::time::Duration::from_secs(30);
/// How long one look at a job in the print queue waits for news of it.
const QUEUE_WAIT: std::time::Duration = std::time::Duration::from_secs(1);
/// The same for a stuck job. The watch still wakes the look at once when the queue reports a change.
const STUCK_QUEUE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The status and the reason a job shows for what the print queue says of it.
/// `waited` is how long the job has waited since it last moved up the queue or
/// the queue last reported a problem.
fn status_in_queue(
    queue: printing::QueueState,
    waited: std::time::Duration,
) -> (JobStatus, Option<String>) {
    match queue {
        printing::QueueState::Printed => (JobStatus::Completed, None),
        printing::QueueState::Cancelled => (
            JobStatus::Failed,
            Some("Cancelled in the print queue".to_string()),
        ),
        printing::QueueState::Waiting {
            problem: Some(problem),
            ..
        } => (JobStatus::Stuck, Some(problem.to_string())),
        printing::QueueState::Waiting { problem: None, .. } if waited >= STUCK_AFTER => (
            JobStatus::Stuck,
            Some("Still in the print queue".to_string()),
        ),
        printing::QueueState::Waiting { problem: None, .. } => (JobStatus::Printing, None),
    }
}

/// The same problem on a printer shows one notification in this long. So labels
/// that keep coming to a printer that stays broken remind the person, and 50
/// labels sent to a paused printer do not show 50.
const NOTIFY_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The stuck-job notifications shown: for each printer (in lowercase, as
/// Windows printer names do not depend on case) and reason, when.
#[derive(Default)]
pub struct ShownProblems(std::collections::HashMap<(String, String), std::time::Instant>);

impl ShownProblems {
    /// Whether `reason` on `printer` shows a notification now. It does unless
    /// it showed one less than `NOTIFY_AGAIN_AFTER` ago, and a yes is remembered.
    fn show(&mut self, printer: &str, reason: &str, now: std::time::Instant) -> bool {
        let problem = (printer.to_lowercase(), reason.to_string());
        if self
            .0
            .get(&problem)
            .is_some_and(|at| now.duration_since(*at) < NOTIFY_AGAIN_AFTER)
        {
            return false;
        }
        self.0.insert(problem, now);
        true
    }

    /// Forget the printer's problems. It printed, so its next problem is news.
    fn forget(&mut self, printer: &str) {
        let printer = printer.to_lowercase();
        self.0
            .retain(|(shown_printer, _), _| *shown_printer != printer);
    }
}

/// Record a job's new status and reason: in the window's list, in the log, and
/// in the window. A job that gets stuck also shows a desktop notification, as
/// often as `ShownProblems` lets its problem show. A repeat of the stored ones
/// does nothing. False when the list no longer holds the job: 100 newer jobs
/// pushed it out.
fn store_job(state: &crate::AppState, job: &PrintJob) -> bool {
    {
        let mut jobs = state
            .print_jobs
            .write()
            .unwrap_or_else(|err| err.into_inner());
        let Some(stored) = jobs.iter_mut().find(|stored| stored.id == job.id) else {
            return false;
        };
        if stored.status == job.status && stored.error == job.error {
            return true;
        }
        *stored = job.clone();
    }

    let reason = job.error.as_deref().unwrap_or_default();
    let notify = {
        let mut shown = state
            .shown_problems
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        match job.status {
            JobStatus::Completed => {
                log::info!("Printed to {}", job.printer);
                shown.forget(&job.printer);
                false
            }
            JobStatus::Stuck => {
                log::warn!("Not printed on {}: {reason}", job.printer);
                shown.show(&job.printer, reason, std::time::Instant::now())
            }
            JobStatus::Failed => {
                log::error!("Print failed for {}: {reason}", job.printer);
                false
            }
            JobStatus::Printing => false,
        }
    };

    state.app_handle.emit("print-job", job).ok();

    if notify {
        use tauri_plugin_notification::NotificationExt;
        let _ = state
            .app_handle
            .notification()
            .builder()
            .title("Label not printed")
            .body(format!("{}: {reason}", job.printer))
            .show();
    }
    true
}

/// Follow a job in the print queue until it prints or someone deletes it,
/// and keep the window's list current.
fn follow_queued_job(
    state: Arc<crate::AppState>,
    mut job: PrintJob,
    mut queued: printing::QueuedJob,
) {
    let mut last_position = None;
    let mut waiting_since = std::time::Instant::now();
    loop {
        let queue = queued.wait(if job.status == JobStatus::Stuck {
            STUCK_QUEUE_WAIT
        } else {
            QUEUE_WAIT
        });
        if let printing::QueueState::Waiting { position, problem } = &queue {
            // A job that moves up the queue is not stuck: a batch of labels waits its turn.
            if let Some(position) = *position {
                if last_position.is_some_and(|last| position < last) {
                    waiting_since = std::time::Instant::now();
                }
                last_position = Some(position);
            }
            // And when a reported problem clears, the job gets the full wait again.
            if problem.is_some() {
                waiting_since = std::time::Instant::now();
            }
        }
        (job.status, job.error) = status_in_queue(queue, waiting_since.elapsed());
        if !store_job(&state, &job)
            || matches!(job.status, JobStatus::Completed | JobStatus::Failed)
        {
            return;
        }
    }
}

async fn print_handler(
    State(state): State<Arc<crate::AppState>>,
    Query(query): Query<PrintQuery>,
    body: Bytes,
) -> Result<Json<PrintResponse>, (StatusCode, String)> {
    if body.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Empty ZPL body".to_string()));
    }

    let data = if query.encoding.as_deref() == Some("base64") {
        base64::engine::general_purpose::STANDARD
            .decode(&body)
            .map_err(|e| (StatusCode::BAD_REQUEST, format!("Invalid base64: {e}")))?
    } else {
        body.to_vec()
    };

    let printer = match query.printer {
        Some(name) => name,
        None => chosen_printer(&state)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
            .ok_or((StatusCode::BAD_REQUEST, "No printer found".to_string()))?,
    };

    let job = run_print_job(&state, printer, data).await;

    if matches!(job.status, JobStatus::Failed) {
        Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            job.error.unwrap_or_default(),
        ))
    } else {
        Ok(Json(PrintResponse { job_id: job.id }))
    }
}

async fn printers_handler() -> Result<Json<Vec<printing::Printer>>, (StatusCode, String)> {
    tokio::task::spawn_blocking(printing::discover)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Task panicked: {e}"),
            )
        })?
        .map(Json)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
}

pub async fn status_handler(State(state): State<Arc<crate::AppState>>) -> Json<StatusResponse> {
    Json(StatusResponse {
        status: "running".to_string(),
        // The release workflow sets a release build's version. Any other build has Cargo.toml's.
        version: state.app_handle.package_info().version.to_string(),
    })
}

pub struct ServerHandle {
    tasks: [tokio::task::JoinHandle<()>; 2],
    cancel: CancellationToken,
}

impl ServerHandle {
    /// Stop both listeners and wait up to 2 seconds for them to finish.
    pub async fn shutdown(self) {
        self.cancel.cancel();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            for task in self.tasks {
                let _ = task.await;
            }
        })
        .await;
    }
}

const RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// Serve `router` on a loopback port. It serves when it can bind the port, and
/// otherwise retries every RETRY_INTERVAL, so a standby Dazzle takes the port
/// over when the serving one exits.
async fn listen(
    router: Router,
    port: u16,
    report: impl Fn(ServerStatus) + Send + 'static,
    cancel: CancellationToken,
) {
    loop {
        match TcpListener::bind(("127.0.0.1", port)).await {
            Ok(listener) => {
                log::info!("HTTP server listening on 127.0.0.1:{port}");
                report(ServerStatus::Serving);
                let shutdown = cancel.clone();
                if let Err(e) = axum::serve(listener, router.clone())
                    .with_graceful_shutdown(async move { shutdown.cancelled().await })
                    .await
                {
                    log::error!("Server error: {e}");
                }
            }
            Err(e) => {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    status = bind_failure_status(port, &e) => {
                        report(status);
                    }
                }
            }
        }

        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(RETRY_INTERVAL) => {}
        }
    }
}

/// Start the Dazzle API and the UPS port.
pub fn start(state: Arc<crate::AppState>) -> ServerHandle {
    crate::set_server_status(&state, ServerStatus::Starting);
    crate::set_ups_status(&state, ServerStatus::Starting);

    let router = Router::new()
        .route("/print", post(print_handler))
        .route("/printers", get(printers_handler))
        .route("/status", get(status_handler))
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024)) // 10 MB
        .layer(CorsLayer::permissive())
        .with_state(state.clone());

    let cancel = CancellationToken::new();

    // A port change restarts the server (`commands::set_config`), so one read is enough.
    let port = state
        .config
        .read()
        .unwrap_or_else(|err| err.into_inner())
        .port;
    let api_state = state.clone();
    let api = tokio::spawn(listen(
        router,
        port,
        move |status| crate::set_server_status(&api_state, status),
        cancel.clone(),
    ));

    let ups_state = state.clone();
    let ups = tokio::spawn(listen(
        crate::ups::router(state),
        crate::ups::PORT,
        move |status| crate::set_ups_status(&ups_state, status),
        cancel.clone(),
    ));

    ServerHandle {
        tasks: [api, ups],
        cancel,
    }
}

/// What a failed bind means: another Dazzle on this PC is serving, or nothing is.
async fn bind_failure_status(port: u16, error: &std::io::Error) -> ServerStatus {
    if another_dazzle_answers(port).await {
        ServerStatus::Standby
    } else if error.kind() == std::io::ErrorKind::AddrInUse {
        ServerStatus::Failed {
            error: format!("Port {port} is in use by another program"),
        }
    } else {
        ServerStatus::Failed {
            error: format!("Failed to bind port {port}: {error}"),
        }
    }
}

/// Whether the program on this port is a Dazzle (it answers GET /status the way status_handler does).
async fn another_dazzle_answers(port: u16) -> bool {
    let exchange = async {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .ok()?;
        stream
            .write_all(b"GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .await
            .ok()?;
        let mut response = String::new();
        stream.read_to_string(&mut response).await.ok()?;

        let (_, body) = response.split_once("\r\n\r\n")?;
        let status: StatusResponse = serde_json::from_str(body).ok()?;
        Some(status.status == "running")
    };

    matches!(
        tokio::time::timeout(std::time::Duration::from_secs(2), exchange).await,
        Ok(Some(true))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn dazzle_status() -> Json<StatusResponse> {
        Json(StatusResponse {
            status: "running".to_string(),
            version: "0.0.0".to_string(),
        })
    }

    async fn free_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        port
    }

    #[tokio::test]
    async fn another_dazzle_answers_when_status_is_served() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().route("/status", get(dazzle_status));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        assert!(another_dazzle_answers(port).await);

        server.abort();
    }

    #[tokio::test]
    async fn another_dazzle_answers_false_when_listener_never_replies() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        assert!(!another_dazzle_answers(port).await);

        drop(listener);
    }

    #[tokio::test]
    async fn another_dazzle_answers_false_when_nothing_listens() {
        let port = free_port().await;
        assert!(!another_dazzle_answers(port).await);
    }

    #[tokio::test]
    async fn bind_failure_is_standby_when_a_dazzle_answers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().route("/status", get(dazzle_status));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let error = std::io::Error::new(std::io::ErrorKind::AddrInUse, "in use");
        assert_eq!(
            bind_failure_status(port, &error).await,
            ServerStatus::Standby
        );

        server.abort();
    }

    #[tokio::test]
    async fn bind_failure_is_in_use_when_a_non_dazzle_holds_the_port() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let error = std::io::Error::new(std::io::ErrorKind::AddrInUse, "in use");

        assert_eq!(
            bind_failure_status(port, &error).await,
            ServerStatus::Failed {
                error: format!("Port {port} is in use by another program"),
            }
        );

        drop(listener);
    }

    #[tokio::test]
    async fn bind_failure_reports_other_errors() {
        let port = free_port().await;
        let error = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");

        assert_eq!(
            bind_failure_status(port, &error).await,
            ServerStatus::Failed {
                error: format!("Failed to bind port {port}: denied"),
            }
        );
    }

    #[tokio::test]
    async fn listen_takes_the_port_over_when_the_serving_dazzle_exits() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().route("/status", get(dazzle_status));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let listen_task = tokio::spawn(listen(
            Router::new(),
            port,
            move |status| {
                send.send(status).ok();
            },
            cancel.clone(),
        ));

        let standby = tokio::time::timeout(std::time::Duration::from_secs(10), receive.recv())
            .await
            .expect("timed out waiting for standby")
            .expect("listen stopped");
        assert_eq!(standby, ServerStatus::Standby);

        server.abort();

        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match receive.recv().await {
                    Some(ServerStatus::Serving) => return,
                    Some(_) => {}
                    None => panic!("listen stopped"),
                }
            }
        })
        .await
        .expect("timed out waiting to serve");

        cancel.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(10), listen_task)
            .await
            .expect("listen did not stop")
            .unwrap();
    }

    #[tokio::test]
    async fn server_status_serializes_to_the_four_shapes() {
        assert_eq!(
            serde_json::to_value(ServerStatus::Starting).unwrap(),
            serde_json::json!({"state": "starting"})
        );
        assert_eq!(
            serde_json::to_value(ServerStatus::Serving).unwrap(),
            serde_json::json!({"state": "serving"})
        );
        assert_eq!(
            serde_json::to_value(ServerStatus::Standby).unwrap(),
            serde_json::json!({"state": "standby"})
        );
        assert_eq!(
            serde_json::to_value(ServerStatus::Failed {
                error: "Port 29100 is in use by another program".to_string(),
            })
            .unwrap(),
            serde_json::json!({"state": "failed", "error": "Port 29100 is in use by another program"})
        );
    }

    #[test]
    fn status_in_queue_printed_is_completed() {
        assert_eq!(
            status_in_queue(printing::QueueState::Printed, std::time::Duration::ZERO),
            (JobStatus::Completed, None)
        );
    }

    #[test]
    fn status_in_queue_cancelled_is_failed() {
        assert_eq!(
            status_in_queue(printing::QueueState::Cancelled, std::time::Duration::ZERO),
            (
                JobStatus::Failed,
                Some("Cancelled in the print queue".to_string())
            )
        );
    }

    #[test]
    fn status_in_queue_a_problem_is_stuck_at_once() {
        assert_eq!(
            status_in_queue(
                printing::QueueState::Waiting {
                    position: Some(1),
                    problem: Some("Printer offline"),
                },
                std::time::Duration::ZERO,
            ),
            (JobStatus::Stuck, Some("Printer offline".to_string()))
        );
    }

    #[test]
    fn status_in_queue_waiting_too_long_is_stuck() {
        assert_eq!(
            status_in_queue(
                printing::QueueState::Waiting {
                    position: Some(2),
                    problem: None,
                },
                STUCK_AFTER,
            ),
            (
                JobStatus::Stuck,
                Some("Still in the print queue".to_string())
            )
        );
    }

    #[test]
    fn status_in_queue_waiting_is_printing() {
        assert_eq!(
            status_in_queue(
                printing::QueueState::Waiting {
                    position: Some(1),
                    problem: None,
                },
                STUCK_AFTER - std::time::Duration::from_secs(1),
            ),
            (JobStatus::Printing, None)
        );
    }

    #[test]
    fn show_first_problem_on_a_printer() {
        let mut shown = ShownProblems::default();
        assert!(shown.show("Zebra", "Printer paused", std::time::Instant::now()));
    }

    #[test]
    fn show_once_for_a_batch() {
        let mut shown = ShownProblems::default();
        let start = std::time::Instant::now();
        let count = (1..=50)
            .filter(|_| shown.show("Zebra", "Printer paused", start))
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn show_when_the_reason_differs() {
        let mut shown = ShownProblems::default();
        let start = std::time::Instant::now();
        assert!(shown.show("Zebra", "Printer paused", start));
        assert!(shown.show("Zebra", "Printer offline", start));
    }

    #[test]
    fn show_on_another_printer() {
        let mut shown = ShownProblems::default();
        let start = std::time::Instant::now();
        assert!(shown.show("Zebra", "Printer offline", start));
        assert!(shown.show("Brother", "Printer offline", start));
    }

    #[test]
    fn show_once_in_ten_minutes_while_labels_keep_coming() {
        let mut shown = ShownProblems::default();
        let start = std::time::Instant::now();
        // A label every 3 minutes for half an hour: minutes 0, 12 and 24 show.
        let count = (0..=30)
            .step_by(3)
            .filter(|minute| {
                let now = start + std::time::Duration::from_secs(minute * 60);
                shown.show("Zebra", "Printer paused", now)
            })
            .count();
        assert_eq!(count, 3);
    }

    #[test]
    fn show_again_when_the_wait_is_over() {
        let mut shown = ShownProblems::default();
        let start = std::time::Instant::now();
        let second = std::time::Duration::from_secs(1);
        assert!(shown.show("Zebra", "Printer paused", start));
        assert!(!shown.show(
            "Zebra",
            "Printer paused",
            start + NOTIFY_AGAIN_AFTER - second
        ));
        assert!(shown.show("Zebra", "Printer paused", start + NOTIFY_AGAIN_AFTER));
    }

    #[test]
    fn show_again_after_forget() {
        let mut shown = ShownProblems::default();
        let start = std::time::Instant::now();
        let minute = std::time::Duration::from_secs(60);
        assert!(shown.show("Zebra", "Printer paused", start));
        assert!(!shown.show("Zebra", "Printer paused", start + minute));
        shown.forget("Zebra");
        assert!(shown.show("Zebra", "Printer paused", start + 2 * minute));
    }

    #[test]
    fn forget_keeps_the_other_printers() {
        let mut shown = ShownProblems::default();
        let start = std::time::Instant::now();
        assert!(shown.show("Zebra", "Printer paused", start));
        assert!(shown.show("Brother", "Printer paused", start));
        shown.forget("Zebra");
        assert!(!shown.show("Brother", "Printer paused", start));
    }

    #[test]
    fn show_and_forget_ignore_the_case_of_a_printer_name() {
        let mut shown = ShownProblems::default();
        let start = std::time::Instant::now();
        assert!(shown.show("Zebra", "Printer paused", start));
        assert!(!shown.show("ZEBRA", "Printer paused", start));
        shown.forget("zebra");
        assert!(shown.show("Zebra", "Printer paused", start));
    }

    #[test]
    fn stuck_serializes_to_stuck() {
        assert_eq!(
            serde_json::to_value(JobStatus::Stuck).unwrap(),
            serde_json::json!("stuck")
        );
    }
}
