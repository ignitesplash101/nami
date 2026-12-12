use std::convert::Infallible;
use std::time::Duration;

use axum::body::Body;
use axum::response::Response;
use bytes::Bytes;
use futures_util::stream;
use http::header::{CACHE_CONTROL, CONTENT_TYPE};
use http::{HeaderName, HeaderValue, StatusCode};
use nami_core::traits::ProgressSink;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::context::RequestContext;

/// Heartbeat interval preventing proxies/NATs from severing silent SSE streams.
pub const SSE_HEARTBEAT_SECONDS: u64 = 5;

/// Default bounded channel capacity for SSE progress streams.
pub const SSE_CHANNEL_CAPACITY: usize = 128;

const X_ACCEL_BUFFERING: HeaderName = HeaderName::from_static("x-accel-buffering");

/// Structured in-band Server-Sent Event frame matching the frontend contract.
#[derive(Debug, Clone, PartialEq)]
pub enum SseEvent {
    Stage {
        stage: String,
        status: String,
    },
    Subset {
        done: usize,
        total: usize,
    },
    Done {
        result: Value,
    },
    Error {
        message: String,
        code: Option<&'static str>,
    },
}

impl Serialize for SseEvent {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            SseEvent::Stage { stage, status } => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("stage", stage)?;
                map.serialize_entry("status", status)?;
                map.end()
            }
            SseEvent::Subset { done, total } => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("stage", "subset")?;
                map.serialize_entry("done", done)?;
                map.serialize_entry("total", total)?;
                map.end()
            }
            SseEvent::Done { result } => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("stage", "done")?;
                map.serialize_entry("result", result)?;
                map.end()
            }
            SseEvent::Error { message, code } => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("stage", "error")?;
                map.serialize_entry("message", message)?;
                map.serialize_entry("code", code)?;
                map.end()
            }
        }
    }
}

/// Create a bounded channel sized for SSE streaming pipelines.
pub fn sse_channel() -> (mpsc::Sender<SseEvent>, mpsc::Receiver<SseEvent>) {
    mpsc::channel(SSE_CHANNEL_CAPACITY)
}

/// Drop guard aborting a spawned background SSE worker when the HTTP client disconnects.
struct AbortOnDropHandle(tokio::task::AbortHandle);

impl Drop for AbortOnDropHandle {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Build an Axum SSE response draining `rx` with an immediate `: connected` preamble
/// and 5-second `: keepalive` heartbeats.
pub fn sse_response_from_rx(rx: mpsc::Receiver<SseEvent>) -> Response {
    sse_response_from_rx_inner(rx, Duration::from_secs(SSE_HEARTBEAT_SECONDS), None)
}

/// Same as [`sse_response_from_rx`], except dropping the response stream (client disconnect)
/// automatically aborts `worker_handle` so non-single-flight workers stop burning CPU/LLM budget.
pub fn sse_response_from_rx_abort_on_drop<T>(
    rx: mpsc::Receiver<SseEvent>,
    worker_handle: tokio::task::JoinHandle<T>,
) -> Response {
    sse_response_from_rx_inner(
        rx,
        Duration::from_secs(SSE_HEARTBEAT_SECONDS),
        Some(AbortOnDropHandle(worker_handle.abort_handle())),
    )
}

/// Variant of [`sse_response_from_rx`] allowing a custom heartbeat duration (for tests).
pub fn sse_response_from_rx_with_heartbeat(
    rx: mpsc::Receiver<SseEvent>,
    heartbeat: Duration,
) -> Response {
    sse_response_from_rx_inner(rx, heartbeat, None)
}

fn sse_response_from_rx_inner(
    rx: mpsc::Receiver<SseEvent>,
    heartbeat: Duration,
    abort_guard: Option<AbortOnDropHandle>,
) -> Response {
    let event_stream = stream::unfold(
        (false, rx, heartbeat, abort_guard),
        |(preamble_sent, mut rx, heartbeat, abort_guard)| async move {
            if !preamble_sent {
                return Some((
                    Ok::<Bytes, Infallible>(Bytes::from_static(b": connected\n\n")),
                    (true, rx, heartbeat, abort_guard),
                ));
            }

            match tokio::time::timeout(heartbeat, rx.recv()).await {
                Ok(Some(event)) => {
                    let frame = match serde_json::to_string(&event) {
                        Ok(json) => Bytes::from(format!("data: {json}\n\n")),
                        Err(err) => {
                            let fallback = serde_json::json!({
                                "stage": "error",
                                "message": format!("Failed to serialize SSE frame: {err}"),
                                "code": Value::Null,
                            });
                            Bytes::from(format!("data: {fallback}\n\n"))
                        }
                    };
                    Some((Ok(frame), (true, rx, heartbeat, abort_guard)))
                }
                Ok(None) => None,
                Err(_) => Some((
                    Ok(Bytes::from_static(b": keepalive\n\n")),
                    (true, rx, heartbeat, abort_guard),
                )),
            }
        },
    );

    let mut response = Response::new(Body::from_stream(event_stream));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(X_ACCEL_BUFFERING, HeaderValue::from_static("no"));
    response
}

/// Bridges `nami_core::traits::ProgressSink` callbacks into an SSE channel and `RequestContext`.
#[derive(Debug, Clone)]
pub struct ChannelProgressSink {
    tx: mpsc::Sender<SseEvent>,
    ctx: Option<RequestContext>,
}

impl ChannelProgressSink {
    pub fn new(tx: mpsc::Sender<SseEvent>, ctx: Option<RequestContext>) -> Self {
        Self { tx, ctx }
    }
}

impl ProgressSink for ChannelProgressSink {
    fn stage(&self, stage: &str, status: &str) {
        let _ = self.tx.try_send(SseEvent::Stage {
            stage: stage.to_string(),
            status: status.to_string(),
        });
    }

    fn subset(&self, done: usize, total: usize) {
        let _ = self.tx.try_send(SseEvent::Subset { done, total });
    }

    fn cache_hit(&self, hit: bool) {
        if let Some(ref ctx) = self.ctx {
            ctx.tag_cache_hit(hit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use futures_util::StreamExt;

    #[test]
    fn sse_event_variants_serialize_to_exact_json_shapes() {
        let stage = serde_json::to_value(SseEvent::Stage {
            stage: "market".to_string(),
            status: "start".to_string(),
        })
        .unwrap();
        assert_eq!(
            stage,
            serde_json::json!({"stage": "market", "status": "start"})
        );

        let subset = serde_json::to_value(SseEvent::Subset { done: 3, total: 8 }).unwrap();
        assert_eq!(
            subset,
            serde_json::json!({"stage": "subset", "done": 3, "total": 8})
        );

        let done = serde_json::to_value(SseEvent::Done {
            result: serde_json::json!({"ok": true}),
        })
        .unwrap();
        assert_eq!(
            done,
            serde_json::json!({"stage": "done", "result": {"ok": true}})
        );

        let coded_err = serde_json::to_value(SseEvent::Error {
            message: "FX missing".to_string(),
            code: Some("marking_unavailable"),
        })
        .unwrap();
        assert_eq!(
            coded_err,
            serde_json::json!({
                "stage": "error",
                "message": "FX missing",
                "code": "marking_unavailable"
            })
        );

        let uncoded_err = serde_json::to_value(SseEvent::Error {
            message: "boom".to_string(),
            code: None,
        })
        .unwrap();
        assert_eq!(
            uncoded_err,
            serde_json::json!({"stage": "error", "message": "boom", "code": null})
        );
    }

    #[tokio::test]
    async fn sse_response_sets_headers_and_emits_preamble_keepalives_and_data() {
        let (tx, rx) = sse_channel();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(90)).await;
            let _ = tx
                .send(SseEvent::Stage {
                    stage: "market".to_string(),
                    status: "start".to_string(),
                })
                .await;
            let _ = tx
                .send(SseEvent::Done {
                    result: serde_json::json!({"total_pnl": -0.05}),
                })
                .await;
        });

        let response = sse_response_from_rx_with_heartbeat(rx, Duration::from_millis(30));
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(CONTENT_TYPE).unwrap(),
            "text/event-stream; charset=utf-8"
        );
        assert_eq!(response.headers().get(CACHE_CONTROL).unwrap(), "no-cache");
        assert_eq!(response.headers().get(X_ACCEL_BUFFERING).unwrap(), "no");

        let mut frames = Vec::new();
        let mut stream = response.into_body().into_data_stream();
        while let Some(chunk) = stream.next().await {
            frames.push(String::from_utf8(chunk.unwrap().to_vec()).unwrap());
        }

        assert_eq!(frames[0], ": connected\n\n");
        let first_keepalive = frames
            .iter()
            .position(|f| f == ": keepalive\n\n")
            .expect("expected at least one keepalive frame during quiet stage");
        let first_data = frames
            .iter()
            .position(|f| f.starts_with("data: "))
            .expect("expected data frame");
        assert!(first_keepalive < first_data);

        let data_frames: Vec<Value> = frames
            .iter()
            .filter_map(|f| {
                f.strip_prefix("data: ")
                    .and_then(|s| s.strip_suffix("\n\n"))
            })
            .map(|j| serde_json::from_str(j).unwrap())
            .collect();
        assert_eq!(data_frames.len(), 2);
        assert_eq!(
            data_frames[0],
            serde_json::json!({"stage": "market", "status": "start"})
        );
        assert_eq!(
            data_frames[1],
            serde_json::json!({"stage": "done", "result": {"total_pnl": -0.05}})
        );
    }

    #[tokio::test]
    async fn client_disconnect_leaves_detached_worker_running_cleanly() {
        let (tx, rx) = sse_channel();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            // Send fails harmlessly after client disconnects; worker still completes.
            let _ = tx
                .send(SseEvent::Stage {
                    stage: "betas".to_string(),
                    status: "done".to_string(),
                })
                .await;
            let _ = done_tx.send(true);
        });

        let response = sse_response_from_rx(rx);
        let mut stream = response.into_body().into_data_stream();
        let first = stream.next().await.unwrap().unwrap();
        assert_eq!(first, Bytes::from_static(b": connected\n\n"));
        // Simulate client disconnect by dropping the stream early.
        drop(stream);

        assert!(done_rx.await.unwrap());
    }

    #[tokio::test]
    async fn channel_progress_sink_forwards_events_and_tags_cache_hit() {
        let (tx, rx) = sse_channel();
        let ctx = RequestContext::new("req-sse".to_string(), "1.1.1.1".to_string());
        let sink = ChannelProgressSink::new(tx, Some(ctx.clone()));

        sink.stage("cache_check", "start");
        sink.subset(2, 4);
        sink.cache_hit(true);
        drop(sink);

        let response = sse_response_from_rx(rx);
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.starts_with(": connected\n\n"));
        assert!(text.contains("\"stage\":\"cache_check\""));
        assert!(text.contains("\"stage\":\"subset\""));
        assert!(text.contains("\"done\":2"));
        assert_eq!(ctx.snapshot_tags().cache_hit, Some(true));
    }
}
