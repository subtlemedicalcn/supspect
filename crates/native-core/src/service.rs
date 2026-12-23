//! Wires the receiver, the worker and the sender into one running service.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use tracing::{error, info, warn};

use crate::config::Config;
use crate::product::{Decision, Product, ProductFactory};
use crate::store::{Store, now};
use crate::{scp, scu};

const POLL: Duration = Duration::from_millis(500);

pub struct Service {
    pub store: Arc<Store>,
    shutdown: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Service {
    /// Open the queue, recover from a crash, build the products and start all threads.
    ///
    /// Fails if the products cannot be built, such as when no GPU is usable.
    pub fn start(config: Config, factory: ProductFactory) -> Result<Self> {
        std::fs::create_dir_all(&config.node.data_dir)
            .with_context(|| format!("creating {}", config.node.data_dir.display()))?;
        let store = Arc::new(Store::open(&config.node.data_dir.join("queue.sqlite"))?);
        let recovered = store.recover(now())?;
        if recovered > 0 {
            warn!("{recovered} series were interrupted during processing and will run again");
        }
        let config = Arc::new(config);
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();

        let (ready_tx, ready_rx) = mpsc::channel::<Result<Vec<String>>>();
        {
            let (config, store, shutdown) = (config.clone(), store.clone(), shutdown.clone());
            threads.push(std::thread::Builder::new().name("worker".into()).spawn(move || {
                let products = match factory() {
                    Ok(p) => {
                        ready_tx.send(Ok(p.iter().map(|p| p.name().to_string()).collect())).ok();
                        p
                    }
                    Err(e) => {
                        ready_tx.send(Err(e)).ok();
                        return;
                    }
                };
                worker_loop(&config, &store, products, &shutdown);
            })?);
        }
        let names = ready_rx.recv().map_err(|_| anyhow!("worker thread ended during start"))??;
        info!(products = ?names, "products ready");

        {
            let (config, store, shutdown) = (config.clone(), store.clone(), shutdown.clone());
            threads.push(std::thread::Builder::new().name("sender".into()).spawn(move || {
                sender_loop(&config, &store, &shutdown);
            })?);
        }
        {
            let (node, store, shutdown) = (config.node.clone(), store.clone(), shutdown.clone());
            let bound = std::net::TcpListener::bind((node.bind.as_str(), node.port))
                .with_context(|| format!("port {} is not available", node.port))?;
            drop(bound);
            threads.push(std::thread::Builder::new().name("receiver".into()).spawn(move || {
                if let Err(e) = scp::serve(node, store, shutdown) {
                    error!("receiver stopped: {e:#}");
                }
            })?);
        }
        Ok(Self { store, shutdown, threads })
    }

    /// Ask every thread to stop and wait for them.
    pub fn stop(self) {
        self.shutdown.store(true, Ordering::Relaxed);
        for t in self.threads {
            t.join().ok();
        }
    }

    /// Run until a thread ends, which only happens on a fatal error.
    pub fn wait(self) {
        for t in self.threads {
            t.join().ok();
        }
    }
}

fn worker_loop(config: &Config, store: &Store, mut products: Vec<Box<dyn Product>>, shutdown: &AtomicBool) {
    let destinations: Vec<String> = config.destinations.iter().map(|d| d.name.clone()).collect();
    while !shutdown.load(Ordering::Relaxed) {
        if let Err(e) = store.promote_ready(config.node.series_quiet_seconds, now()) {
            error!("queue error: {e:#}");
        }
        let claimed = match store.claim_ready(now()) {
            Ok(Some(c)) => c,
            Ok(None) => {
                std::thread::sleep(POLL);
                continue;
            }
            Err(e) => {
                error!("queue error: {e:#}");
                std::thread::sleep(POLL);
                continue;
            }
        };
        let series = &claimed.series;
        let uid = series.series_instance_uid.clone();

        let mut reasons = Vec::new();
        let chosen = products.iter_mut().find(|p| match p.decide(series) {
            Decision::Accept => true,
            Decision::Decline(r) => {
                reasons.push(format!("{}: {r}", p.name()));
                false
            }
        });
        let Some(product) = chosen else {
            let reason = if reasons.is_empty() { "no product installed".to_string() } else { reasons.join("; ") };
            info!(series = %uid, "not enhanced: {reason}");
            store.skip(&uid, &reason, now()).unwrap_or_else(|e| error!("queue error: {e:#}"));
            continue;
        };
        let name = product.name().to_string();

        let out_dir = config.node.data_dir.join("outgoing").join(&uid);
        let started = std::time::Instant::now();
        let result = prepare_dir(&out_dir).and_then(|()| {
            catch_unwind(AssertUnwindSafe(|| product.process(series, &out_dir)))
                .unwrap_or_else(|_| Err(anyhow!("product panicked")))
        });
        match result {
            Ok(outputs) => {
                info!(series = %uid, product = %name, outputs = outputs.len(), "processed in {:.2?}", started.elapsed());
                store
                    .finish_processing(&uid, &name, &outputs, &destinations, now())
                    .unwrap_or_else(|e| error!("queue error: {e:#}"));
            }
            Err(e) => {
                let attempts = claimed.attempts + 1;
                let retry_at = (attempts < config.retry.max_process_attempts)
                    .then(|| now() + config.retry.backoff_seconds(attempts) as i64);
                error!(series = %uid, product = %name, attempts, "processing failed: {e:#}");
                store
                    .fail_processing(&uid, &name, &format!("{e:#}"), retry_at, now())
                    .unwrap_or_else(|e| error!("queue error: {e:#}"));
            }
        }
    }
}

/// Make `dir` exist and be empty, so a rerun after a crash starts clean.
fn prepare_dir(dir: &PathBuf) -> Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    std::fs::create_dir_all(dir)?;
    Ok(())
}

fn sender_loop(config: &Config, store: &Store, shutdown: &AtomicBool) {
    while !shutdown.load(Ordering::Relaxed) {
        let due = match store.due_outputs(now(), 200) {
            Ok(d) => d,
            Err(e) => {
                error!("queue error: {e:#}");
                Vec::new()
            }
        };
        if due.is_empty() {
            std::thread::sleep(POLL);
            continue;
        }
        let mut by_dest: BTreeMap<String, Vec<_>> = BTreeMap::new();
        for o in due {
            by_dest.entry(o.destination.clone()).or_default().push(o);
        }
        for (dest_name, outputs) in by_dest {
            let Some(dest) = config.destination(&dest_name) else {
                for o in &outputs {
                    store
                        .mark_send_failed(o.id, "destination no longer configured", None, now())
                        .unwrap_or_else(|e| error!("queue error: {e:#}"));
                }
                continue;
            };
            let files: Vec<PathBuf> = outputs.iter().map(|o| o.path.clone()).collect();
            let results = scu::send_files(&config.node.ae_title, dest, &files);
            for (o, r) in outputs.iter().zip(results) {
                let res = match r {
                    Ok(()) => {
                        info!(series = %o.series_instance_uid, destination = %dest_name, "sent {}", o.path.display());
                        store.mark_sent(o.id, now())
                    }
                    Err(e) => {
                        let attempts = o.attempts + 1;
                        let retry_at = (attempts < config.retry.max_send_attempts)
                            .then(|| now() + config.retry.backoff_seconds(attempts) as i64);
                        warn!(series = %o.series_instance_uid, destination = %dest_name, attempts, "send failed: {e:#}");
                        store.mark_send_failed(o.id, &format!("{e:#}"), retry_at, now())
                    }
                };
                res.unwrap_or_else(|e| error!("queue error: {e:#}"));
            }
        }
    }
}
