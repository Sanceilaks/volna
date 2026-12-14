//! Run the pinned yt-dlp-ejs bundle in a fresh QuickJS runtime per solve.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use rquickjs::{Context, Function, Runtime};
use serde::Deserialize;
use tokio::sync::Semaphore;
use volna_core::ResolveError;

const LIB: &str = include_str!("../vendor/yt.solver.lib.min.js");
const CORE: &str = include_str!("../vendor/yt.solver.core.min.js");
const SETUP: &str = r#"
function require(name) {
    const dependency = (lib.lib ?? lib)[name];
    if (dependency === undefined) throw new Error("Missing EJS dependency");
    return dependency;
}
function structuredClone(value) {
    return JSON.parse(JSON.stringify(value));
}
"#;
const BUDGET: Duration = Duration::from_secs(25);
const HEAP_LIMIT: usize = 384 * 1024 * 1024;
const STACK_LIMIT: usize = 1024 * 1024;

#[derive(Clone)]
pub(super) struct Solver {
    slots: Arc<Semaphore>,
}

impl Solver {
    pub(super) fn new() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(1)),
        }
    }

    pub(super) async fn solve(
        &self,
        request_id: u64,
        player: String,
        signatures: Vec<String>,
        throttles: Vec<String>,
    ) -> Result<Solved, ResolveError> {
        let permit = Arc::clone(&self.slots).try_acquire_owned().map_err(|_| {
            log::debug!("youtube.solver.rejected request_id={request_id} reason=busy");
            ResolveError::Upstream("youtube_solver_busy")
        })?;

        let cancel_on_drop = CancelOnDrop(Arc::new(AtomicBool::new(false)));
        let cancelled = Arc::clone(&cancel_on_drop.0);
        tokio::task::spawn_blocking(move || {
            // Keep the permit until QuickJS actually stops, even if the request is dropped.
            let _permit = permit;
            let started = Instant::now();
            log::debug!(
                "youtube.solver.started request_id={request_id} signature_challenges={} n_challenges={} player_bytes={} budget_ms={}",
                signatures.len(), throttles.len(), player.len(), BUDGET.as_millis()
            );
            match evaluate(&player, &signatures, &throttles, &cancelled) {
                Ok(solved) => {
                    log::debug!(
                        "youtube.solver.finished request_id={request_id} result=ok signatures_solved={} n_solved={} elapsed_ms={}",
                        solved.signatures.len(), solved.throttles.len(), started.elapsed().as_millis()
                    );
                    Ok(solved)
                }
                Err(reason) => {
                    log::debug!(
                        "youtube.solver.finished request_id={request_id} result=failed reason={reason} elapsed_ms={}",
                        started.elapsed().as_millis()
                    );
                    Err(ResolveError::Upstream("youtube_solver_failed"))
                }
            }
        })
        .await
        .map_err(|_| {
            log::debug!("youtube.solver.failed request_id={request_id} reason=worker_join");
            ResolveError::Upstream("youtube_solver_failed")
        })?
    }
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Solved {
    pub(super) signatures: HashMap<String, String>,
    pub(super) throttles: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Output {
    Result { responses: Vec<Response> },
    Error,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    Result { data: HashMap<String, String> },
    Error,
}

fn evaluate(
    player: &str,
    signatures: &[String],
    throttles: &[String],
    cancelled: &Arc<AtomicBool>,
) -> Result<Solved, &'static str> {
    if cancelled.load(Ordering::Relaxed) {
        return Err("cancelled");
    }
    let challenges = [("sig", signatures), ("n", throttles)];
    let requests = challenges
        .into_iter()
        .filter(|(_, values)| !values.is_empty())
        .map(|(kind, values)| serde_json::json!({ "type": kind, "challenges": values }))
        .collect::<Vec<_>>();
    let input = serde_json::json!({
        "type": "player",
        "player": player,
        "requests": requests,
        "output_preprocessed": false
    })
    .to_string();

    let runtime = Runtime::new().map_err(|_| "runtime_init")?;
    runtime.set_memory_limit(HEAP_LIMIT);
    runtime.set_max_stack_size(STACK_LIMIT);
    let deadline = Instant::now() + BUDGET;
    let interrupt = Arc::clone(cancelled);
    runtime.set_interrupt_handler(Some(Box::new(move || {
        interrupt.load(Ordering::Relaxed) || Instant::now() >= deadline
    })));
    let context = Context::full(&runtime).map_err(|_| "context_init")?;
    let output: String = context
        .with(|ctx| {
            ctx.eval::<(), _>(LIB)?;
            ctx.eval::<(), _>(SETUP)?;
            ctx.eval::<(), _>(CORE)?;
            let solve: Function =
                ctx.eval("(input) => JSON.stringify(jsc.default(JSON.parse(input)))")?;
            solve.call((input,))
        })
        .map_err(|error| {
            if cancelled.load(Ordering::Relaxed) {
                "cancelled"
            } else if Instant::now() >= deadline {
                "deadline"
            } else if matches!(error, rquickjs::Error::Allocation) {
                "allocation"
            } else {
                "js_evaluation"
            }
        })?;

    let Output::Result { responses } =
        serde_json::from_str(&output).map_err(|_| "invalid_output")?
    else {
        return Err("ejs_error");
    };
    if responses.len() != requests.len() {
        return Err("invalid_response_count");
    }
    let mut responses = responses.into_iter();
    let mut results = |inputs: &[String]| {
        if inputs.is_empty() {
            return HashMap::new();
        }
        match responses.next() {
            Some(Response::Result { data }) => data,
            _ => HashMap::new(),
        }
    };
    let signatures = results(signatures);
    let throttles = results(throttles);
    if signatures.is_empty() && throttles.is_empty() {
        return Err("no_challenges_solved");
    }
    Ok(Solved {
        signatures,
        throttles,
    })
}

#[cfg(test)]
mod tests {
    use super::{Arc, AtomicBool, evaluate};

    #[test]
    fn rejects_a_player_without_solvers() {
        let player = "(function () { var missing = true; }).call(this);";
        assert!(
            evaluate(
                player,
                &["signature".into()],
                &["throttling".into()],
                &Arc::new(AtomicBool::new(false))
            )
            .is_err()
        );
    }
}
