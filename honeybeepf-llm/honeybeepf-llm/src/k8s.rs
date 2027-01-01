//! Kubernetes pod identity resolution.
//!
//! Maps PIDs from eBPF events to Kubernetes pod metadata by:
//! 1. Parsing `/proc/{pid}/cgroup` to extract container IDs
//! 2. Watching pods on the current node via the K8s API
//! 3. Caching the mapping: cgroup_id → container_id → PodInfo

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use futures::StreamExt;
use k8s_openapi::api::{batch::v1::Job, core::v1::Pod};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, OwnerReference};
use kube::{
    Api, Client,
    runtime::{WatchStreamExt, watcher},
};
use log::{debug, warn};

/// Workload label value for a pod whose owner cannot be named.
pub const UNATTRIBUTED: &str = "unattributed";
/// Fewest time between two cgroup-tree searches for a cgroup_id missing from the cache (nested PID namespace).
const REFILL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
/// Most cgroups noted per container: a container can make any number below its own.
const MAX_CONTAINER_CGROUPS: usize = 16;

/// Kubernetes pod identity resolved from a PID/cgroup_id.
#[derive(Debug, Clone)]
pub struct PodInfo {
    pub pod_name: String,
    pub namespace: String,
    /// Owner kind: "Deployment", "Rollout", "CronJob", "StatefulSet", "Pod" (no owner), etc.; None if unresolvable.
    pub workload_kind: Option<String>,
    /// Owner name, e.g. "my-app" (Deployment name).
    pub workload_name: Option<String>,
    /// (metric attribute, value) of each allowlisted label the pod has.
    pub pod_labels: Vec<(String, String)>,
}

/// Thread-safe resolver: PID/cgroup_id → PodInfo.
///
/// Designed to be wrapped in `Arc` and shared across probe handler closures
/// (which run in `spawn_blocking` threads).
pub struct PodResolver {
    /// Whether the host kernel uses cgroup v2 (unified hierarchy).
    ///
    /// On cgroup v2, `bpf_get_current_cgroup_id()` returns a unique ID per
    /// container, so we can cache `cgroup_id → container_id` for O(1) lookups.
    /// On cgroup v1, the helper always returns 1 (root), so caching would
    /// incorrectly map all PIDs to the first container seen.
    cgroup_v2: bool,
    /// cgroup_id → container_id (parsed from /proc/{pid}/cgroup, cached).
    /// Only populated when `cgroup_v2 = true`.
    cgroup_cache: RwLock<HashMap<u64, Option<String>>>,
    /// container_id (short 12-char prefix) → PodInfo.
    /// Populated and updated by the K8s watcher task.
    pod_store: RwLock<HashMap<String, Arc<PodInfo>>>,
    /// (pod label key, metric attribute) of each label copied onto LLM metrics.
    pod_labels: Vec<(String, String)>,
    /// False when the agent runs in a nested PID namespace: event PIDs are then not this /proc's, and
    /// /proc/<pid>/cgroup could name another process, so a cache miss is looked up in the cgroup tree.
    pid_lookup: bool,
    /// When the cgroup tree was last searched on a miss, so a burst of misses searches it once.
    last_refill: std::sync::Mutex<Option<std::time::Instant>>,
    /// Set when only some namespaces are recorded: their containers' cgroups go into the eBPF scope.
    scope: Option<Scope>,
}

/// Namespaces whose pods' TLS data the probes may copy, and how a container cgroup joins or leaves the
/// set the eBPF side checks.
pub struct Scope {
    namespaces: HashSet<String>,
    /// The same containers by id, for userspace: the AEAD scan reads the memory of these only.
    containers: Arc<ScopeContainers>,
    /// Adds (`true`) or removes (`false`) a cgroup id.
    update: Box<dyn Fn(u64, bool) + Send + Sync>,
}

impl Scope {
    pub fn new(
        namespaces: impl IntoIterator<Item = String>,
        containers: Arc<ScopeContainers>,
        update: impl Fn(u64, bool) + Send + Sync + 'static,
    ) -> Self {
        Self {
            namespaces: namespaces.into_iter().collect(),
            containers,
            update: Box::new(update),
        }
    }
}

/// Short ids of the containers in the scope's pods; empty until the pod watcher adds them.
#[derive(Default)]
pub struct ScopeContainers(RwLock<HashSet<String>>);

impl ScopeContainers {
    /// Whether `pid` runs in a container of the scope; false when its container cannot be read.
    pub fn contains_pid(&self, pid: u32) -> bool {
        extract_container_id(pid).is_some_and(|cid| self.contains(&cid))
    }

    fn contains(&self, cid: &str) -> bool {
        self.0.read().is_ok_and(|ids| ids.contains(cid))
    }

    fn set(&self, cid: &str, add: bool) {
        if let Ok(mut ids) = self.0.write() {
            if add {
                ids.insert(cid.to_string());
            } else {
                ids.remove(cid);
            }
        }
    }
}

impl Default for PodResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl PodResolver {
    pub fn new() -> Self {
        Self::with_pod_labels(&[])
    }

    /// Resolver that also copies the given pod labels onto LLM metrics.
    pub fn with_pod_labels(allowlist: &[String]) -> Self {
        Self {
            cgroup_v2: detect_cgroup_v2(),
            cgroup_cache: RwLock::new(HashMap::new()),
            pod_store: RwLock::new(HashMap::new()),
            pod_labels: pod_label_attrs(allowlist),
            pid_lookup: true,
            last_refill: std::sync::Mutex::new(None),
            scope: None,
        }
    }

    /// Record only the pods of the scope's namespaces: their containers' cgroups are added as they show.
    pub fn with_scope(mut self, scope: Scope) -> Self {
        self.scope = Some(scope);
        self
    }

    /// Cache the cgroups of container `cid` in place of those noted before, and add them to a scope that covers it.
    fn note_cgroups(&self, namespace: &str, cid: &str, cgroup_ids: &[u64]) {
        if cgroup_ids.is_empty() {
            return;
        }
        let scope = self.scope_of(namespace);
        if let Ok(mut cache) = self.cgroup_cache.write() {
            cache.retain(|cgroup_id, v| {
                let kept = v.as_deref() != Some(cid) || cgroup_ids.contains(cgroup_id);
                if !kept && let Some(scope) = scope {
                    (scope.update)(*cgroup_id, false);
                }
                kept
            });
            cache.extend(cgroup_ids.iter().map(|id| (*id, Some(cid.to_string()))));
        }
        if let Some(scope) = scope {
            scope.containers.set(cid, true);
            for cgroup_id in cgroup_ids {
                (scope.update)(*cgroup_id, true);
            }
        }
    }

    /// The scope of `namespace`'s containers, when a scope is set and covers it.
    fn scope_of(&self, namespace: &str) -> Option<&Scope> {
        self.scope
            .as_ref()
            .filter(|s| s.namespaces.contains(namespace))
    }

    /// Resolve cache misses from the cgroup tree, not `/proc/<pid>/cgroup`, when event PIDs are not this /proc's.
    pub fn without_pid_lookup(mut self) -> Self {
        self.pid_lookup = false;
        self
    }

    /// Resolve a PID + cgroup_id to pod metadata.
    ///
    /// Returns cached result in O(1) for known cgroup_ids.
    /// On cache miss, reads `/proc/{pid}/cgroup` to extract the container ID,
    /// then looks it up in the pod store.
    pub fn resolve(&self, pid: u32, cgroup_id: u64) -> Option<Arc<PodInfo>> {
        // Fast path: use the cgroup_id → container_id cache.
        // This is only valid on cgroup v2, where bpf_get_current_cgroup_id()
        // returns a unique ID per container. On cgroup v1 it always returns 1
        // (the root), which would poison the cache for all PIDs.
        if self.cgroup_v2
            && let Ok(cache) = self.cgroup_cache.read()
            && let Some(cached) = cache.get(&cgroup_id)
        {
            return match cached {
                Some(container_id) => self.pod_store.read().ok()?.get(container_id).cloned(),
                None => None, // Known non-container PID
            };
        }

        if !self.pid_lookup {
            return self.refill_and_get(cgroup_id);
        }

        // Slow path: parse /proc/{pid}/cgroup.
        // Always correct on both cgroup v1 and v2.
        let container_id = extract_container_id(pid);

        // Cache the result only on cgroup v2 where IDs are meaningful.
        // Only cache if we actually found a container_id. If the process already
        // exited (/proc/{pid} gone), we'd cache None and overwrite a valid
        // pre-warmed entry.
        if self.cgroup_v2
            && container_id.is_some()
            && let Ok(mut cache) = self.cgroup_cache.write()
        {
            cache.insert(cgroup_id, container_id.clone());
        }

        // Look up in pod_store
        container_id.and_then(|cid| self.pod_store.read().ok()?.get(&cid).cloned())
    }

    /// The pod a process belongs to, read from `/proc/<pid>/cgroup` (no cgroup_id at hand).
    pub fn resolve_pid(&self, pid: u32) -> Option<Arc<PodInfo>> {
        let container_id = extract_container_id(pid)?;
        self.pod_store.read().ok()?.get(&container_id).cloned()
    }

    /// Look up the cgroup id of every known container not cached yet, at most once a second, then retry.
    fn refill_and_get(&self, cgroup_id: u64) -> Option<Arc<PodInfo>> {
        if !self.cgroup_v2 {
            return None;
        }
        {
            let mut last = self.last_refill.lock().ok()?;
            if last.is_some_and(|t| t.elapsed() < REFILL_INTERVAL) {
                return None;
            }
            *last = Some(std::time::Instant::now());
        }
        let known: Vec<String> = self.pod_store.read().ok()?.keys().cloned().collect();
        let cached: std::collections::HashSet<String> = self
            .cgroup_cache
            .read()
            .ok()?
            .values()
            .flatten()
            .cloned()
            .collect();
        for cid in known.iter().filter(|cid| !cached.contains(*cid)) {
            let ids = lookup_cgroup_ids_by_container(cid);
            if let Ok(mut cache) = self.cgroup_cache.write() {
                cache.extend(ids.into_iter().map(|id| (id, Some(cid.clone()))));
            }
        }
        let cid = self.cgroup_cache.read().ok()?.get(&cgroup_id)?.clone()?;
        self.pod_store.read().ok()?.get(&cid).cloned()
    }

    /// Start the K8s pod watcher background task.
    ///
    /// Watches pods on the specified node and keeps the pod_store updated.
    pub async fn start_k8s_watcher(
        self: &Arc<Self>,
        node_name: String,
    ) -> Result<tokio::task::JoinHandle<()>> {
        let client = Client::try_default()
            .await
            .context("Failed to create K8s client (not running in cluster?)")?;

        let handle = self.spawn_pod_watcher(client, &node_name);

        // Start cache cleanup task
        self.start_cache_cleanup_task();

        Ok(handle)
    }

    /// Spawn the task that keeps pod_store in sync with the pods on `node_name`.
    fn spawn_pod_watcher(
        self: &Arc<Self>,
        client: Client,
        node_name: &str,
    ) -> tokio::task::JoinHandle<()> {
        let jobs_client = client.clone();
        // Pods are namespaced resources, but we want to watch across all namespaces on this node.
        // Therefore, we use Api::all() to get cluster-wide visibility.
        let api: Api<Pod> = Api::all(client);
        let watcher_config = watcher::Config {
            field_selector: Some(format!("spec.nodeName={node_name}")),
            ..Default::default()
        };

        let resolver = Arc::clone(self);

        tokio::spawn(async move {
            // The bare watcher re-lists on the next poll after an error; without backoff a 403 is a busy loop.
            let stream = watcher(api, watcher_config).default_backoff();
            tokio::pin!(stream);
            // (namespace, name) of each pod a (re-)list returned so far; a re-list sends no Delete for the rest.
            let mut listed: Option<HashSet<(String, String)>> = None;

            while let Some(event) = stream.next().await {
                match event {
                    Ok(watcher::Event::Apply(pod) | watcher::Event::InitApply(pod)) => {
                        if let (Some(listed), Some(name)) = (listed.as_mut(), &pod.metadata.name) {
                            let namespace = pod.metadata.namespace.clone().unwrap_or_default();
                            listed.insert((namespace, name.clone()));
                        }
                        let cronjob = resolver.lookup_cronjob(&jobs_client, &pod).await;
                        resolver.apply_pod_event(&pod, false, cronjob);
                    }
                    Ok(watcher::Event::Delete(pod)) => {
                        resolver.apply_pod_event(&pod, true, None);
                    }
                    Ok(watcher::Event::Init) => listed = Some(HashSet::new()),
                    Ok(watcher::Event::InitDone) => {
                        if let Some(listed) = listed.take() {
                            resolver.forget_pods_not_listed(&listed);
                        }
                    }
                    Err(e) => {
                        // One line per backoff step, not per request.
                        warn!("K8s pod watcher error: {e}. Will retry.");
                    }
                }
            }

            warn!("K8s pod watcher stream ended");
        })
    }

    async fn lookup_cronjob(&self, client: &Client, pod: &Pod) -> Option<String> {
        let (namespace, job) = self.unresolved_job(pod)?;
        cronjob_of(client, namespace, job).await
    }

    /// Namespace and Job name of a Job pod not yet stored with its CronJob.
    fn unresolved_job<'a>(&self, pod: &'a Pod) -> Option<(&'a str, &'a str)> {
        let owner = controller_owner(&pod.metadata)
            .filter(|o| o.kind == "Job" && o.api_version.starts_with("batch/"))?;
        // Pending pods have no container IDs and so no store entry to fill.
        if extract_container_ids_from_pod(pod).is_empty() {
            return None;
        }
        // Stored as a Job: no CronJob owner, or the last lookup failed; ask again.
        let stored = self.stored_info(&pod.metadata);
        if stored.is_some_and(|i| i.workload_kind.as_deref() != Some("Job")) {
            return None;
        }
        Some((pod.metadata.namespace.as_deref()?, owner.name.as_str()))
    }

    /// Stored info of the same pod, also under an earlier container ID after a restart.
    fn stored_info(&self, metadata: &ObjectMeta) -> Option<Arc<PodInfo>> {
        let (name, namespace) = (metadata.name.as_deref()?, metadata.namespace.as_deref()?);
        let store = self.pod_store.read().ok()?;
        store
            .values()
            .find(|i| i.pod_name == name && i.namespace == namespace)
            .cloned()
    }

    /// (metric attribute, value) of the allowlisted labels a pod has; read from every event, as labels can change.
    fn allowlisted_labels(&self, metadata: &ObjectMeta) -> Vec<(String, String)> {
        let Some(labels) = metadata.labels.as_ref() else {
            return Vec::new();
        };
        self.pod_labels
            .iter()
            .filter_map(|(key, attr)| {
                let value = labels.get(key).filter(|v| !v.is_empty())?;
                Some((attr.clone(), value.clone()))
            })
            .collect()
    }

    /// Container ids stored for a pod.
    fn stored_ids(&self, namespace: &str, pod_name: &str) -> Vec<String> {
        let Ok(store) = self.pod_store.read() else {
            return Vec::new();
        };
        store
            .iter()
            .filter(|(_, i)| i.pod_name == pod_name && i.namespace == namespace)
            .map(|(cid, _)| cid.clone())
            .collect()
    }

    /// Drop containers that are gone: their stored pod, their place in the scope and their cgroups.
    fn forget_containers(&self, namespace: &str, gone: &[String]) {
        if gone.is_empty() {
            return;
        }
        if let Ok(mut store) = self.pod_store.write() {
            for cid in gone {
                store.remove(cid);
            }
        }
        let scope = self.scope_of(namespace);
        if let Some(scope) = scope {
            for cid in gone {
                scope.containers.set(cid, false);
            }
        }
        if let Ok(mut cache) = self.cgroup_cache.write() {
            cache.retain(|cgroup_id, v| {
                let kept = v.as_ref().is_none_or(|id| !gone.contains(id));
                if !kept && let Some(scope) = scope {
                    (scope.update)(*cgroup_id, false);
                }
                kept
            });
        }
    }

    /// Drop every stored pod a completed (re-)list did not return: it was deleted while the watch was down.
    fn forget_pods_not_listed(&self, listed: &HashSet<(String, String)>) {
        let mut gone: HashMap<String, Vec<String>> = HashMap::new();
        if let Ok(store) = self.pod_store.read() {
            for (cid, info) in store.iter() {
                if !listed.contains(&(info.namespace.clone(), info.pod_name.clone())) {
                    gone.entry(info.namespace.clone())
                        .or_default()
                        .push(cid.clone());
                }
            }
        }
        for (namespace, cids) in gone {
            self.forget_containers(&namespace, &cids);
        }
    }

    /// Process a pod event from the K8s API watcher.
    fn apply_pod_event(&self, pod: &Pod, is_delete: bool, cronjob: Option<String>) {
        let metadata = &pod.metadata;
        let pod_name = match &metadata.name {
            Some(n) => n.clone(),
            None => return,
        };
        let namespace = metadata.namespace.clone().unwrap_or_default();

        // Extract container IDs from pod status
        let container_ids = extract_container_ids_from_pod(pod);
        let stored = self.stored_ids(&namespace, &pod_name);

        if is_delete {
            let mut gone = stored;
            gone.extend(container_ids);
            gone.sort_unstable();
            gone.dedup();
            self.forget_containers(&namespace, &gone);
        } else {
            // A restarted container has a new id the status lists instead of the old one; a status listing none
            // (still pending) says nothing. Dropped after the new ids are stored, as the old entry holds the workload.
            let replaced: Vec<_> = stored
                .into_iter()
                .filter(|cid| !container_ids.is_empty() && !container_ids.contains(cid))
                .collect();
            // Pre-warm cgroup_id cache: resolve cgroup_id from cgroup path on disk
            // so that short-lived processes (e.g. cat, curl) can be mapped to pods
            // even after they exit.
            if self.cgroup_v2 {
                for cid in &container_ids {
                    self.note_cgroups(&namespace, cid, &lookup_cgroup_ids_by_container(cid));
                }
            }
            // A pod's owner does not change: keep the stored workload unless a lookup just found the CronJob.
            let (workload_kind, workload_name) = match (cronjob, self.stored_info(metadata)) {
                (None, Some(prev)) => (prev.workload_kind.clone(), prev.workload_name.clone()),
                (cronjob, _) => workload_of(metadata, cronjob).unzip(),
            };
            let info = Arc::new(PodInfo {
                pod_name,
                namespace,
                workload_kind,
                workload_name,
                pod_labels: self.allowlisted_labels(metadata),
            });

            if let Ok(mut store) = self.pod_store.write() {
                for cid in container_ids {
                    store.insert(cid, Arc::clone(&info));
                }
            }
            self.forget_containers(&info.namespace, &replaced);
        }
    }

    /// Periodically evict stale cgroup_cache entries whose container_id
    /// no longer exists in pod_store.
    fn start_cache_cleanup_task(self: &Arc<Self>) {
        let resolver = Arc::clone(self);
        let shutdown = crate::probes::shutdown_flag();

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_mins(1));
            loop {
                interval.tick().await;
                if shutdown.load(Ordering::Relaxed) {
                    break;
                }

                resolver.evict_stale_cgroups();
            }
        });
    }

    /// Drop cgroup_cache entries whose container_id is missing from pod_store.
    fn evict_stale_cgroups(&self) {
        // Same order as resolve(): cgroup_cache before pod_store, or a queued watcher write deadlocks both.
        if let (Ok(mut cgroup_cache), Ok(pod_store)) =
            (self.cgroup_cache.write(), self.pod_store.read())
        {
            cgroup_cache.retain(|_, v| v.as_ref().is_none_or(|cid| pod_store.contains_key(cid)));
        }
    }
}

/// Detects whether the host kernel uses cgroup v2 (unified hierarchy).
///
/// Returns `true` if `/sys/fs/cgroup/cgroup.controllers` exists, which is
/// only present on cgroup v2. On cgroup v1, that file does not exist and
/// the filesystem is split across per-subsystem mount points.
///
/// This detection matters for `bpf_get_current_cgroup_id()`: on v2, it
/// returns a unique ID per container; on v1, it always returns 1 (root).
pub(crate) fn detect_cgroup_v2() -> bool {
    std::path::Path::new("/sys/fs/cgroup/cgroup.controllers").exists()
}

/// Metric attribute for each allowlisted pod label; Prometheus label names allow only `[a-zA-Z0-9_]`.
fn pod_label_attrs(allowlist: &[String]) -> Vec<(String, String)> {
    let mut attrs: Vec<(String, String)> = Vec::new();
    for key in allowlist.iter().filter(|k| !k.is_empty()) {
        let name: String = key
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let attr = format!("target.pod.label.{name}");
        if let Some((first, _)) = attrs.iter().find(|(_, a)| *a == attr) {
            warn!("Pod labels {first} and {key} both map to {attr}; only {first} is recorded");
            continue;
        }
        attrs.push((key.clone(), attr));
    }
    attrs
}

fn controller_owner(metadata: &ObjectMeta) -> Option<&OwnerReference> {
    let refs = metadata.owner_references.as_ref()?;
    refs.iter()
        .find(|r| r.controller == Some(true))
        .or_else(|| refs.first())
}

/// Owner kinds of a ReplicaSet, by the pod label that holds the ReplicaSet's name suffix.
const RS_OWNERS: [(&str, &str); 2] = [
    ("Deployment", "pod-template-hash"),
    ("Rollout", "rollouts-pod-template-hash"),
];

/// Owning workload (kind, name) of a pod; `cronjob` is the owner of its Job, if looked up.
fn workload_of(metadata: &ObjectMeta, cronjob: Option<String>) -> Option<(String, String)> {
    let Some(owner) = controller_owner(metadata) else {
        return Some(("Pod".to_string(), metadata.name.clone()?));
    };
    if owner.kind.is_empty() || owner.name.is_empty() {
        return None;
    }
    let workload = match owner.kind.as_str() {
        // Deployments and Argo Rollouts name their ReplicaSets "<owner>-<hash label value>".
        "ReplicaSet" => match RS_OWNERS.iter().find_map(|&(kind, hash_label)| {
            let hash = metadata.labels.as_ref()?.get(hash_label)?;
            let name = owner.name.strip_suffix(hash.as_str())?.strip_suffix('-')?;
            (!name.is_empty()).then_some((kind, name))
        }) {
            Some((kind, name)) => (kind.to_string(), name.to_string()),
            None => (owner.kind.clone(), owner.name.clone()),
        },
        "Job" => match cronjob {
            Some(cronjob) => ("CronJob".to_string(), cronjob),
            None => (owner.kind.clone(), owner.name.clone()),
        },
        _ => (owner.kind.clone(), owner.name.clone()),
    };
    Some(workload)
}

/// Name of the CronJob that owns `job`; pods only reference their Job, so this needs an API get.
async fn cronjob_of(client: &Client, namespace: &str, job: &str) -> Option<String> {
    static WARNED: AtomicBool = AtomicBool::new(false);
    let api: Api<Job> = Api::namespaced(client.clone(), namespace);
    // Bounded: the pod watcher waits on this before it handles the next pod event.
    let error = match tokio::time::timeout(Duration::from_secs(5), api.get_opt(job)).await {
        Ok(Ok(found)) => {
            return controller_owner(&found?.metadata)
                .filter(|o| o.kind == "CronJob" && !o.name.is_empty())
                .map(|o| o.name.clone());
        }
        Ok(Err(e)) => e.to_string(),
        Err(_) => "timed out".to_string(),
    };
    if WARNED.swap(true, Ordering::Relaxed) {
        debug!("Cannot get Job {namespace}/{job}: {error}");
    } else {
        warn!(
            "Cannot get Job {namespace}/{job}: {error}; CronJob pods keep their Job label (chart grants jobs get)"
        );
    }
    None
}

/// Extract container IDs from a pod's status.
///
/// Returns short (12-char) container ID strings.
fn extract_container_ids_from_pod(pod: &Pod) -> Vec<String> {
    let mut ids = Vec::new();

    if let Some(status) = &pod.status {
        for containers in [
            &status.container_statuses,
            &status.init_container_statuses,
            &status.ephemeral_container_statuses,
        ]
        .into_iter()
        .flatten()
        {
            for cs in containers {
                if let Some(cid) = &cs.container_id {
                    // Format: "containerd://<64hex>" or "docker://<64hex>"
                    if let Some(hex_id) = cid.rsplit("://").next()
                        && hex_id.len() >= 12
                    {
                        ids.push(hex_id[..12].to_string());
                    }
                }
            }
        }
    }

    ids
}

/// Parse `/proc/{pid}/cgroup` to extract the container ID.
///
/// Supports both cgroup v1 and v2 formats:
/// - v2: `0::/kubepods/besteffort/pod<uid>/<64-hex-container-id>`
/// - v1: `12:memory:/kubepods/besteffort/pod<uid>/<64-hex-container-id>`
/// - systemd scope: `cri-containerd-<64hex>.scope` or `docker-<64hex>.scope`
/// - CRI-O cgroupfs: `crio-<64hex>`
/// - any of these with cgroups below, such as crun's `crio-<64hex>.scope/container`
fn extract_container_id(pid: u32) -> Option<String> {
    let path = format!("/proc/{pid}/cgroup");
    let content = std::fs::read_to_string(&path).ok()?;

    for line in content.lines() {
        if let Some(id) = parse_container_id_from_cgroup_line(line) {
            return Some(id);
        }
    }
    None
}

/// Extract a container ID from a single cgroup line.
///
/// Returns the first 12 characters of a 64-char hex container ID.
fn parse_container_id_from_cgroup_line(line: &str) -> Option<String> {
    // Get the path portion after "hierarchy-ID:controller-list:"
    let path = line.splitn(3, ':').nth(2)?;

    // Skip lines that don't look like container cgroups
    if !path.contains("kubepods") && !path.contains("docker") && !path.contains("containerd") {
        return None;
    }

    // Only the first id below the pods' cgroup is the runtime's: a pod can name the cgroups under its own container.
    let pods = path.find("kubepods").unwrap_or(0);
    let id = path[pods..].split('/').find_map(container_id)?;
    Some(id[..12].to_string())
}

/// The id in a container's cgroup name: "<64hex>", "cri-containerd-<64hex>.scope", or CRI-O cgroupfs "crio-<64hex>".
fn container_id(name: &str) -> Option<&str> {
    let inner = name.strip_suffix(".scope").unwrap_or(name);
    inner.rsplit('-').next().filter(|id| is_container_id(id))
}

/// Check if a string looks like a 64-char hex container ID.
fn is_container_id(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Look up the cgroup_ids (inode numbers) of a container by scanning cgroup paths.
///
/// On cgroup v2, each container has a directory under /sys/fs/cgroup whose inode
/// number matches `bpf_get_current_cgroup_id()`. We find it by searching for the
/// container ID in the cgroup filesystem.
fn lookup_cgroup_ids_by_container(short_container_id: &str) -> Vec<u64> {
    // The chart mounts the host's cgroup tree at /host/sys/fs/cgroup; outside a pod, /sys/fs/cgroup is the host's.
    let host_path = Path::new("/host/sys/fs/cgroup");
    let path = if host_path.exists() {
        host_path
    } else {
        Path::new("/sys/fs/cgroup")
    };
    container_cgroup_ids(path, short_container_id)
}

/// Inodes of the container's own cgroup and the nearest ones below it: crun runs its processes in a `container` child.
fn container_cgroup_ids(root: &Path, short_container_id: &str) -> Vec<u64> {
    use std::os::unix::fs::MetadataExt;

    let mut dirs: VecDeque<PathBuf> = find_container_cgroup(root, short_container_id)
        .into_iter()
        .collect();
    let mut ids = Vec::new();
    while let Some(dir) = dirs.pop_front() {
        if let Ok(meta) = std::fs::metadata(&dir) {
            ids.push(meta.ino());
        }
        let room = MAX_CONTAINER_CGROUPS.saturating_sub(ids.len() + dirs.len());
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let below = entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()));
            dirs.extend(below.map(|e| e.path()).take(room));
        }
    }
    ids
}

/// The first cgroup below `dir` that is the container's own (see `is_container_cgroup`).
fn find_container_cgroup(dir: &Path, short_container_id: &str) -> Option<PathBuf> {
    // Below a pod's container the names can be the pod's choice, so another container is not looked for there.
    let in_pods = dir.to_string_lossy().contains("kubepods");
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if is_container_cgroup(&name, short_container_id) {
            return Some(path);
        }
        if in_pods && container_id(&name).is_some() {
            continue;
        }
        if let Some(found) = find_container_cgroup(&path, short_container_id) {
            return Some(found);
        }
    }
    None
}

/// Whether cgroup `name` (`<id>`, `<runtime>-<id>` or `<runtime>-<id>.scope`) is the container's own cgroup.
fn is_container_cgroup(name: &str, short_container_id: &str) -> bool {
    let name = name.strip_suffix(".scope").unwrap_or(name);
    let (prefix, id) = name.rsplit_once('-').unwrap_or(("", name));
    // CRI-O names its monitor's cgroup crio-conmon-<id>, under the pod or system.slice; TLS runs in crio-<id>.
    id.starts_with(short_container_id) && !prefix.ends_with("conmon")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_cgroup_v2_plain() {
        let line = "0::/kubepods/besteffort/podabc123/a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2";
        let id = parse_container_id_from_cgroup_line(line);
        assert_eq!(id, Some("a1b2c3d4e5f6".to_string()));
    }

    #[test]
    fn test_parse_cgroup_v1() {
        let line = "12:memory:/kubepods/besteffort/podxyz/a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2";
        let id = parse_container_id_from_cgroup_line(line);
        assert_eq!(id, Some("a1b2c3d4e5f6".to_string()));
    }

    #[test]
    fn test_parse_cgroup_systemd_scope_containerd() {
        let line = "0::/kubepods.slice/kubepods-besteffort.slice/kubepods-besteffort-pod123.slice/cri-containerd-a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2.scope";
        let id = parse_container_id_from_cgroup_line(line);
        assert_eq!(id, Some("a1b2c3d4e5f6".to_string()));
    }

    #[test]
    fn test_parse_cgroup_systemd_scope_docker() {
        let line = "0::/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod456.slice/docker-a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2.scope";
        let id = parse_container_id_from_cgroup_line(line);
        assert_eq!(id, Some("a1b2c3d4e5f6".to_string()));
    }

    #[test]
    fn test_parse_cgroup_crio_with_and_without_scope() {
        let hex = "a1b2c3d4e5f6".repeat(5) + "a1b2";
        let want = Some("a1b2c3d4e5f6".to_string());
        let lines = [
            format!(
                "0::/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod1.slice/crio-{hex}.scope"
            ),
            format!("0::/kubepods/besteffort/pod1234/crio-{hex}"),
            format!("12:memory:/kubepods/burstable/pod1234/crio-{hex}"),
        ];
        for line in &lines {
            assert_eq!(parse_container_id_from_cgroup_line(line), want, "{line}");
        }
        // The pod's own cgroup, and a name whose last part is not a whole 64-hex id.
        for line in [
            "0::/kubepods.slice/kubepods-besteffort.slice/kubepods-besteffort-pod1a2b3c4d_5e6f.slice",
            &format!("0::/kubepods/besteffort/pod1234/crio-{}", &hex[..63]),
            &format!("0::/kubepods/besteffort/pod1234/crio-{}x", &hex[..63]),
        ] {
            assert_eq!(parse_container_id_from_cgroup_line(line), None, "{line}");
        }
    }

    #[test]
    fn test_parse_non_container_cgroup() {
        let line = "0::/user.slice/user-1000.slice/session-1.scope";
        let id = parse_container_id_from_cgroup_line(line);
        assert_eq!(id, None);
    }

    #[test]
    fn test_parse_empty_cgroup() {
        let line = "0::/";
        let id = parse_container_id_from_cgroup_line(line);
        assert_eq!(id, None);
    }

    #[test]
    fn test_cgroup_lookup_skips_crio_conmon_cgroup() {
        use std::os::unix::fs::MetadataExt;
        let root = std::env::temp_dir().join(format!("hb-cgroup-lookup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // (container cgroup, conmon cgroup created before or after it): cgroupfs, systemd, systemd with conmon_cgroup = "pod".
        let layouts = [
            (
                "kubepods/besteffort/pod{i}/crio-{id}",
                Some("kubepods/besteffort/pod{i}/crio-conmon-{id}"),
            ),
            (
                "kubepods.slice/pod{i}.slice/crio-{id}.scope",
                Some("system.slice/crio-conmon-{id}.scope"),
            ),
            (
                "kubepods.slice/pod{i}.slice/crio-{id}.scope",
                Some("kubepods.slice/pod{i}.slice/crio-conmon-{id}.scope"),
            ),
            ("kubepods/burstable/pod{i}/{id}", None),
            (
                "kubepods.slice/pod{i}.slice/cri-containerd-{id}.scope",
                None,
            ),
        ];
        for (i, (container, conmon)) in layouts.iter().enumerate() {
            for conmon_first in [true, false] {
                let id = format!("{i:x}{}", u8::from(conmon_first)).repeat(32);
                let path =
                    |p: &str| root.join(p.replace("{i}", &i.to_string()).replace("{id}", &id));
                let mut dirs = vec![path(container)];
                dirs.extend(conmon.map(path));
                if conmon_first {
                    dirs.reverse();
                }
                for dir in &dirs {
                    std::fs::create_dir_all(dir).expect("mkdir");
                }
                let want = std::fs::metadata(path(container)).expect("stat").ino();
                let got = container_cgroup_ids(&root, &id[..12]);
                assert_eq!(got, [want], "{container} with conmon {conmon:?}");
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_parse_cgroup_with_cgroups_below_the_container() {
        let hex = "a1b2c3d4e5f6".repeat(5) + "a1b2";
        let other = "f0".repeat(32);
        let slice = "kubepods.slice/kubepods-besteffort.slice/kubepods-besteffort-pod1.slice";
        for path in [
            // crun under systemd: its default sub-cgroup, and one named by an annotation the node lets pods set.
            format!("/{slice}/crio-{hex}.scope/container"),
            format!("/{slice}/crio-{hex}.scope/a/b"),
            // Seen from the agent's own cgroup namespace.
            format!("/../../kubepods-besteffort-pod1.slice/crio-{hex}.scope/container"),
            format!("/{slice}/cri-containerd-{hex}.scope/init.scope"),
            // A pod that names a cgroup below its own after another container does not become that container.
            format!("/{slice}/crio-{hex}.scope/crio-{other}.scope"),
            format!("/{slice}/crio-{hex}.scope/kubepods/besteffort/pod2/{other}"),
            // A node that is itself a container (kind on cgroup v1).
            format!("/docker/{other}/kubepods/besteffort/pod1/{hex}"),
        ] {
            let line = format!("0::{path}");
            let got = parse_container_id_from_cgroup_line(&line);
            assert_eq!(got.as_deref(), Some("a1b2c3d4e5f6"), "{line}");
        }
    }

    #[test]
    fn test_cgroup_lookup_takes_the_cgroups_below_the_container() {
        use std::os::unix::fs::MetadataExt;
        let root = std::env::temp_dir().join(format!("hb-cgroup-below-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (id, other) = ("a1".repeat(32), "f0".repeat(32));
        let scope = format!("kubepods.slice/kubepods-pod1.slice/crio-{id}.scope");
        let mkdir = |below: &str| {
            let dir = root.join(format!("{scope}{below}"));
            std::fs::create_dir_all(&dir).expect("mkdir");
            std::fs::metadata(dir).expect("stat").ino()
        };
        let want = [mkdir(""), mkdir("/container"), mkdir("/container/app")];
        assert_eq!(container_cgroup_ids(&root, &id[..12]), want);

        // A cgroup this container named after another one is not the other's.
        mkdir(&format!("/crio-{other}.scope"));
        assert!(container_cgroup_ids(&root, &other[..12]).is_empty());

        for i in 0..2 * MAX_CONTAINER_CGROUPS {
            mkdir(&format!("/container/{i}"));
        }
        let ids = container_cgroup_ids(&root, &id[..12]);
        assert_eq!(ids.len(), MAX_CONTAINER_CGROUPS);
        assert!(ids.contains(&want[1]), "the nearest cgroups come first");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_resolver_returns_none_without_k8s() {
        let resolver = PodResolver::new();
        // pid 1 (init) won't have a container cgroup
        assert!(resolver.resolve(1, 12345).is_none());
    }

    #[test]
    fn test_resolver_does_not_cache_exited_pid() {
        let resolver = PodResolver {
            cgroup_v2: true,
            ..PodResolver::new()
        };
        // u32::MAX is above pid_max, so /proc/<pid>/cgroup never exists.
        assert!(resolver.resolve(u32::MAX, 99999).is_none());
        assert!(!resolver.cgroup_cache.read().unwrap().contains_key(&99999));
    }

    /// resolve() holds cgroup_cache(R) while it reads pod_store; if cleanup held pod_store(R)
    /// while waiting for cgroup_cache(W), a queued watcher write would block resolve() for good.
    #[test]
    fn test_cache_cleanup_does_not_hold_pod_store_while_waiting() {
        let resolver = Arc::new(PodResolver {
            cgroup_v2: true,
            ..PodResolver::new()
        });
        let resolve_guard = resolver.cgroup_cache.read().expect("cgroup_cache lock");

        let cleanup = {
            let resolver = Arc::clone(&resolver);
            std::thread::spawn(move || resolver.evict_stale_cgroups())
        };
        // Give cleanup time to park on the cgroup_cache write lock.
        std::thread::sleep(Duration::from_millis(200));

        let watcher_can_write = resolver.pod_store.try_write().is_ok();
        drop(resolve_guard);
        cleanup.join().expect("cleanup thread");
        assert!(
            watcher_can_write,
            "cleanup holds pod_store while waiting for cgroup_cache"
        );
    }

    fn owner(kind: &str, name: &str, controller: Option<bool>) -> OwnerReference {
        OwnerReference {
            kind: kind.to_string(),
            name: name.to_string(),
            controller,
            ..Default::default()
        }
    }

    fn pod_meta(owners: Vec<OwnerReference>, hash: Option<&str>) -> ObjectMeta {
        ObjectMeta {
            name: Some("p-1".to_string()),
            namespace: Some("team-a".to_string()),
            owner_references: (!owners.is_empty()).then_some(owners),
            labels: hash.map(|h| [("pod-template-hash".to_string(), h.to_string())].into()),
            ..Default::default()
        }
    }

    fn workload(kind: &str, name: &str) -> Option<(String, String)> {
        Some((kind.to_string(), name.to_string()))
    }

    #[test]
    fn test_workload_owner_chains() {
        let meta = |kind: &str, name: &str, hash: Option<&str>| {
            pod_meta(vec![owner(kind, name, Some(true))], hash)
        };
        let rs = |name: &str, hash| meta("ReplicaSet", name, hash);
        // Argo Rollouts names its ReplicaSets "<rollout>-<hash>" under its own hash label.
        let argo = |name: &str, hash: &str| {
            let mut m = rs(name, None);
            m.labels = Some([("rollouts-pod-template-hash".into(), hash.into())].into());
            m
        };
        // The controller reference wins over an earlier non-controller owner.
        let two = vec![
            owner("Secret", "s", None),
            owner("StatefulSet", "db", Some(true)),
        ];
        let cases = [
            (rs("api-h1", Some("h1")), None, Some("Deployment/api")),
            (rs("app-v2-h1", Some("h1")), None, Some("Deployment/app-v2")),
            // A ReplicaSet not made by a Deployment: no hash label, or a name that does not end in it.
            (rs("web-abc", None), None, Some("ReplicaSet/web-abc")),
            (rs("web-abc", Some("xyz")), None, Some("ReplicaSet/web-abc")),
            (rs("h1", Some("h1")), None, Some("ReplicaSet/h1")),
            (argo("api-6f7d8", "6f7d8"), None, Some("Rollout/api")),
            (argo("api-6f7d8", "xyz"), None, Some("ReplicaSet/api-6f7d8")),
            (meta("Job", "r-1", None), Some("r"), Some("CronJob/r")),
            (meta("Job", "r-1", None), None, Some("Job/r-1")),
            (meta("DaemonSet", "ds", None), None, Some("DaemonSet/ds")),
            (meta("Job", "", None), None, None),
            (pod_meta(vec![], None), None, Some("Pod/p-1")),
            (pod_meta(two, None), None, Some("StatefulSet/db")),
        ];
        for (meta, cronjob, want) in cases {
            let got = workload_of(&meta, cronjob.map(str::to_string));
            let got = got.map(|(kind, name)| format!("{kind}/{name}"));
            assert_eq!(got.as_deref(), want, "{:?}", meta.owner_references);
        }
    }

    #[test]
    fn test_job_pod_cronjob_retried_until_found_then_kept() {
        use k8s_openapi::api::core::v1::{ContainerStatus, PodStatus};
        let resolver = PodResolver {
            cgroup_v2: false,
            ..PodResolver::new()
        };
        let mut job = owner("Job", "report-29345678", Some(true));
        job.api_version = "batch/v1".to_string();
        let mut pod = Pod {
            metadata: pod_meta(vec![job], None),
            ..Default::default()
        };
        let with_container = |pod: &mut Pod, hex: &str| {
            pod.status = Some(PodStatus {
                container_statuses: Some(vec![ContainerStatus {
                    container_id: Some(format!("containerd://{}", hex.repeat(32))),
                    ..Default::default()
                }]),
                ..Default::default()
            });
        };
        let stored = |r: &PodResolver| {
            r.stored_info(&pod_meta(vec![], None))
                .and_then(|i| i.workload_kind.clone().zip(i.workload_name.clone()))
        };
        // Pending: no container yet, so nothing to look up.
        assert_eq!(resolver.unresolved_job(&pod), None);

        with_container(&mut pod, "ab");
        let pending = Some(("team-a", "report-29345678"));
        assert_eq!(resolver.unresolved_job(&pod), pending);
        // A failed lookup labels the Job for now and is retried on the next event.
        resolver.apply_pod_event(&pod, false, None);
        assert_eq!(stored(&resolver), workload("Job", "report-29345678"));
        assert_eq!(resolver.unresolved_job(&pod), pending);
        resolver.apply_pod_event(&pod, false, Some("report".to_string()));
        assert_eq!(resolver.unresolved_job(&pod), None);

        // Later events, also after a container restart, keep the CronJob without a lookup.
        with_container(&mut pod, "cd");
        assert_eq!(resolver.unresolved_job(&pod), None);
        resolver.apply_pod_event(&pod, false, None);
        assert_eq!(stored(&resolver), workload("CronJob", "report"));

        let mut other = pod;
        other.metadata.name = Some("p-2".to_string());
        other.metadata.owner_references = Some(vec![owner("Job", "vj", Some(true))]);
        assert_eq!(resolver.unresolved_job(&other), None, "not a batch/v1 Job");
    }

    #[test]
    fn test_every_kind_of_container_belongs_to_its_pod() {
        use k8s_openapi::api::core::v1::{ContainerStatus, PodStatus};
        let status = |hex: &str| {
            Some(vec![ContainerStatus {
                container_id: Some(format!("containerd://{}", hex.repeat(32))),
                ..Default::default()
            }])
        };
        let pod = Pod {
            metadata: pod_meta(vec![], None),
            status: Some(PodStatus {
                container_statuses: status("ab"),
                init_container_statuses: status("cd"),
                // Added by `kubectl debug`.
                ephemeral_container_statuses: status("ef"),
                ..Default::default()
            }),
            ..Default::default()
        };
        let want = ["ab", "cd", "ef"].map(|hex| hex.repeat(6));
        assert_eq!(extract_container_ids_from_pod(&pod), want);
    }

    #[test]
    fn test_scope_gets_the_cgroups_of_pods_in_its_namespaces_and_loses_them_on_delete() {
        use k8s_openapi::api::core::v1::{ContainerStatus, PodStatus};
        let updates = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = updates.clone();
        let containers = Arc::new(ScopeContainers::default());
        let resolver = PodResolver::new().with_scope(Scope::new(
            ["team-a".to_string()],
            containers.clone(),
            move |id, add| {
                seen.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((id, add));
            },
        ));
        let (cid, other) = ("ab".repeat(6), "cd".repeat(6));
        resolver.note_cgroups("team-a", &cid, &[7]);
        resolver.note_cgroups("team-b", &other, &[8]);
        let taken = |u: &std::sync::Mutex<Vec<(u64, bool)>>| {
            std::mem::take(&mut *u.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
        };
        assert_eq!(taken(&updates), [(7, true)], "team-b is out of scope");
        assert!(containers.contains(&cid) && !containers.contains(&other));
        // A cgroup the container no longer has leaves the scope.
        resolver.note_cgroups("team-a", &cid, &[7, 9]);
        assert_eq!(taken(&updates), [(7, true), (9, true)]);
        resolver.note_cgroups("team-a", &cid, &[7]);
        assert_eq!(taken(&updates), [(9, false), (7, true)]);

        let pod = Pod {
            metadata: pod_meta(vec![], None),
            status: Some(PodStatus {
                container_statuses: Some(vec![ContainerStatus {
                    container_id: Some(format!("containerd://{}", "ab".repeat(32))),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            ..Default::default()
        };
        resolver.apply_pod_event(&pod, true, None);
        assert_eq!(taken(&updates), [(7, false)]);
        assert!(
            !containers.contains(&cid),
            "a deleted pod's containers leave the scope"
        );
    }

    #[test]
    fn test_a_restarted_container_leaves_the_store_and_the_scope() {
        use k8s_openapi::api::core::v1::{ContainerStatus, PodStatus};
        let updates = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = updates.clone();
        let containers = Arc::new(ScopeContainers::default());
        let resolver = PodResolver {
            cgroup_v2: false,
            ..PodResolver::new().with_scope(Scope::new(
                ["team-a".to_string()],
                containers.clone(),
                move |id, add| {
                    seen.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((id, add));
                },
            ))
        };
        let pod = |hex: Option<&str>| Pod {
            metadata: pod_meta(vec![], None),
            status: Some(PodStatus {
                container_statuses: Some(vec![ContainerStatus {
                    container_id: hex.map(|h| format!("containerd://{}", h.repeat(32))),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (old, new) = ("ab".repeat(6), "cd".repeat(6));
        resolver.apply_pod_event(&pod(Some("ab")), false, None);
        resolver.note_cgroups("team-a", &old, &[7]);
        let stored = || resolver.stored_ids("team-a", "p-1");

        // Waiting to restart, the status lists no id: nothing is dropped yet.
        resolver.apply_pod_event(&pod(None), false, None);
        assert_eq!(stored(), std::slice::from_ref(&old));
        // Restarted under a new id: the old one leaves the store, the scope and the kernel set.
        resolver.apply_pod_event(&pod(Some("cd")), false, None);
        assert_eq!(stored(), std::slice::from_ref(&new));
        assert!(!containers.contains(&old));
        let taken = updates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(taken, [(7, true), (7, false)]);

        // A delete whose status still names the old id drops every id stored for the pod.
        resolver.apply_pod_event(&pod(Some("ab")), true, None);
        assert!(stored().is_empty());
    }

    /// An API server that refuses every request (RBAC removed) must not be hammered with re-lists.
    #[tokio::test]
    async fn test_watcher_backs_off_on_api_403() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&requests);
        let body = r#"{"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure","message":"pods is forbidden","reason":"Forbidden","code":403}"#;
        let response = format!(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let server = tokio::spawn(async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::Relaxed);
                let response = response.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = conn.read(&mut buf).await;
                    let _ = conn.write_all(response.as_bytes()).await;
                });
            }
        });

        let config = kube::Config::new(format!("http://{addr}").parse().unwrap());
        let client = Client::try_from(config).unwrap();
        let watcher = Arc::new(PodResolver::new()).spawn_pod_watcher(client, "node-a");

        tokio::time::sleep(Duration::from_secs(2)).await;
        watcher.abort();
        server.abort();
        let n = requests.load(Ordering::Relaxed);
        assert!(n >= 1, "the watcher never reached the fake API server");
        assert!(
            n <= 10,
            "{n} API requests in 2 s: the watcher retries without backoff"
        );
    }

    /// A pod deleted while the watch was down (410 Gone, then a re-list) gets no Delete event and must still go.
    #[tokio::test]
    async fn test_relist_forgets_pods_deleted_while_watch_was_down() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (lists, watches) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let relist = Arc::new(tokio::sync::Notify::new());
        let cid = "ab".repeat(32);
        let pod = format!(
            r#"{{"apiVersion":"v1","kind":"Pod","metadata":{{"name":"p-1","namespace":"team-a","uid":"u1","resourceVersion":"1"}},"status":{{"containerStatuses":[{{"name":"c","containerID":"containerd://{cid}","image":"x","imageID":"","ready":true,"restartCount":0}}]}}}}"#
        );
        let (l, w, r) = (
            Arc::clone(&lists),
            Arc::clone(&watches),
            Arc::clone(&relist),
        );
        let server = tokio::spawn(async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                let mut buf = vec![0u8; 8192];
                let n = conn.read(&mut buf).await.unwrap_or(0);
                let is_watch = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .is_some_and(|line| line.contains("watch=true"));
                let (l, w, r, pod) = (Arc::clone(&l), Arc::clone(&w), Arc::clone(&r), pod.clone());
                tokio::spawn(async move {
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n";
                    let body = if is_watch && w.fetch_add(1, Ordering::Relaxed) == 0 {
                        r#"{"type":"ERROR","object":{"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure","reason":"Expired","code":410}}"#.to_string() + "\n"
                    } else if is_watch {
                        let _ = conn.write_all(format!("{head}\r\n").as_bytes()).await;
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        return;
                    } else {
                        // The pod is gone by the re-list, which waits until the test saw the first list stored.
                        let items = if l.fetch_add(1, Ordering::Relaxed) == 0 {
                            pod
                        } else {
                            r.notified().await;
                            String::new()
                        };
                        format!(
                            r#"{{"kind":"PodList","apiVersion":"v1","metadata":{{"resourceVersion":"5"}},"items":[{items}]}}"#
                        )
                    };
                    let resp = format!("{head}Content-Length: {}\r\n\r\n{body}", body.len());
                    let _ = conn.write_all(resp.as_bytes()).await;
                });
            }
        });

        let config = kube::Config::new(format!("http://{addr}").parse().unwrap());
        let client = Client::try_from(config).unwrap();
        let resolver = Arc::new(PodResolver {
            cgroup_v2: false,
            ..PodResolver::new()
        });
        let watcher = resolver.spawn_pod_watcher(client, "node-a");
        let stored = || resolver.stored_ids("team-a", "p-1");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while stored().is_empty() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            stored(),
            [cid[..12].to_string()],
            "the first list stores the pod"
        );
        relist.notify_one();
        while !stored().is_empty() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        watcher.abort();
        server.abort();
        let (lists, watches) = (
            lists.load(Ordering::Relaxed),
            watches.load(Ordering::Relaxed),
        );
        assert!(lists >= 2, "no re-list (lists {lists}, watches {watches})");
        assert!(
            stored().is_empty(),
            "a pod missing from the re-list is still stored"
        );
    }

    #[test]
    fn test_pod_labels_copied_from_allowlist_and_refreshed() {
        use k8s_openapi::api::core::v1::{ContainerStatus, PodStatus};
        // The second version key maps to the same attribute, so the first one wins.
        let (v1, v2) = ("app.kubernetes.io/version", "app-kubernetes-io/version");
        let allow = ["variant", v1, v2, "", "tier"].map(str::to_string);
        let resolver = PodResolver {
            cgroup_v2: false,
            ..PodResolver::with_pod_labels(&allow)
        };
        let status = ContainerStatus {
            container_id: Some(format!("containerd://{}", "ab".repeat(32))),
            ..Default::default()
        };
        let mut pod = Pod {
            metadata: pod_meta(vec![], None),
            status: Some(PodStatus {
                container_statuses: Some(vec![status]),
                ..Default::default()
            }),
            ..Default::default()
        };
        let stored = |pod: &Pod, labels: &[(&str, &str)]| {
            let mut pod = pod.clone();
            let labels = labels.iter().map(|&(k, v)| (k.into(), v.into()));
            pod.metadata.labels = Some(labels.chain([("other".into(), "x".into())]).collect());
            resolver.apply_pod_event(&pod, false, None);
            let info = resolver.stored_info(&pod.metadata).expect("pod stored");
            let attrs = info.pod_labels.iter().map(|(a, v)| format!("{a}={v}"));
            attrs.collect::<Vec<_>>()
        };
        assert_eq!(
            stored(
                &pod,
                &[("variant", "b"), (v1, "1.2"), (v2, "9"), ("tier", "")]
            ),
            [
                "target.pod.label.variant=b",
                "target.pod.label.app_kubernetes_io_version=1.2"
            ]
        );
        // A relabelled pod gets its new value; a removed label is dropped.
        assert_eq!(
            stored(&pod, &[("variant", "a")]),
            ["target.pod.label.variant=a"]
        );

        pod.metadata.labels = Some([("variant".into(), "b".into())].into());
        let none = PodResolver {
            cgroup_v2: false,
            ..PodResolver::new()
        };
        none.apply_pod_event(&pod, false, None);
        let info = none.stored_info(&pod.metadata).expect("pod stored");
        assert!(info.pod_labels.is_empty(), "empty allowlist adds no labels");
    }
}
