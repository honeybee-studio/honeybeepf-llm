# Security review

For the security and platform teams who approve the agent before it runs. Every statement comes from the chart, the code or the CI workflows and describes the chart's defaults unless an option is named; what has not been tested says so. [Known gaps](#8-known-gaps) collects the open issues. To report a vulnerability, follow [`SECURITY.md`](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/SECURITY.md).

## At a glance

| Question | Answer |
|---|---|
| What is it? | A DaemonSet that reads TLS plaintext in memory on its node to find LLM API calls and exports token and cost metrics. Not a proxy; it never changes a call or its result. |
| Privileged? | No `privileged: true`. All capabilities dropped, six added back ([Privileges](#2-privileges)). AppArmor unconfined for the agent container. |
| Runs as root? | Yes, uid 0, with `hostPID`. A compromised agent has root-level access to the node. |
| Host filesystem? | The cgroup tree, tracefs and debugfs, read-only. `/proc/<pid>/root` still reaches other filesystems through `hostPID`. |
| Reads plaintext? | Yes, in memory only, until a connection is known not to be an LLM call ([Data handling](#3-data-handling)). |
| What leaves the node? | OTLP metrics and log lines. Never request or response bodies, keys, or headers other than the host name. |
| What did it do? | Audit events log every library and executable it attached to, plaintext capture and the providers and prices it loaded, as JSON with `LOG_FORMAT=json` ([Logs](guides/logs.md)). |
| Listening ports? | None. |
| In the request path? | No proxy, but the uprobes run in the application's thread on every `SSL_read`/`SSL_write` ([Failure behaviour](#5-failure-behaviour)). |
| Image? | Chainguard `glibc-dynamic`: glibc, libgcc and CA certificates, no shell or package manager; no known vulnerabilities in a Trivy scan when built. |
| Signed? | Images (with SBOM and provenance) and the release chart, by keyless cosign, from 0.3.1 ([Supply chain](#7-supply-chain)). |

## 1. Kernel hooks

Every program only reads or observes: none changes a syscall result, drops or redirects a packet, or modifies data.

| Group | Programs | Attach to | Read | On by default |
|---|---|---|---|---|
| LLM, OpenSSL | `probe_ssl_*` | `SSL_read`, `SSL_write` and their `_ex` variants, `SSL_do_handshake`, `SSL_free`, in each `libssl` or executable that exports them; `gnutls_record_recv`, `gnutls_record_send` and `gnutls_deinit` in each `libgnutls` | up to 16 KB of a read and 4 KB of a write; otherwise pointers only | yes |
| LLM, Go | `probe_go_tls_*` | `crypto/tls` `(*Conn).Write`, `Read`, each return of `Read`, and `Close` in Go 1.20+ executables | the same limits | yes (`builtinProbes.llm.executables`) |
| LLM, built-in TLS | `probe_aead_*` | the `seal`, `open`, `init` and `cleanup` functions of a BoringSSL or aws-lc built into an executable, found by the AEAD table scan ([Data handling](#3-data-handling)); `tcp_sendmsg` and `tcp_recvmsg` (kprobes) once a table is found | the same limits; socket pointers | no (`builtinProbes.llm.aead`, experimental) |
| LLM, discovery | `probe_exec`, `probe_ssl_task_exit`, `probe_lib_open_fentry` (kprobe fallback without BTF) | `sched_process_exec`, `sched_process_exit`, `do_sys_openat2` | pid, `comm`, thread id, opened path | yes |
| Plaintext | `plaintext_connect4`, `plaintext_sockops`, `plaintext_skmsg`, `plaintext_skskb` | the host's cgroup v2 root and a sockhash | up to 4 KB of a send and 64 KB of a receive on watched sockets | only when a provider sets `plaintext` |

- **Plaintext programs** act only on sockets to the configured endpoints. `plaintext_connect4` always allows the connect and the data programs always return `SK_PASS`; `sk_msg` may linearize a message before copying it, and the bytes delivered are unchanged. They need cgroup v2 and Linux 5.10+, else they stay off with a log line.

<details markdown>
<summary>Every program, one by one</summary>

| Program | Type | Attaches to | Purpose | Reads |
|---|---|---|---|---|
| `probe_ssl_rw_enter` | uprobe | `SSL_read`, `SSL_write` entry | record the buffer pointer and length | `SSL*`, buffer pointer |
| `probe_ssl_read_exit` / `probe_ssl_write_exit` | uretprobe | `SSL_read` / `SSL_write` return | copy the decrypted bytes | up to 16 KB of a read, 4 KB of a write |
| `probe_ssl_rw_ex_enter` | uprobe | `SSL_read_ex`, `SSL_write_ex` entry | the same for the `_ex` variants | `SSL*`, buffer and count pointers |
| `probe_ssl_read_ex_exit` / `probe_ssl_write_ex_exit` | uretprobe | `SSL_read_ex` / `SSL_write_ex` return | copy the decrypted bytes | up to 16 KB of a read, 4 KB of a write |
| `probe_ssl_do_handshake_enter` / `_exit` | uprobe / uretprobe | `SSL_do_handshake` | start the latency timer; mark a reused `SSL*` | the `SSL*` pointer |
| `probe_ssl_free` | uprobe | `SSL_free` | end the connection's stream | the `SSL*` pointer |
| `probe_go_tls_*` | uprobe | Go `crypto/tls` `(*Conn).Write`, `Read`, `Read` returns, `Close` | the same, for Go executables | buffer contents within the same limits |
| `probe_aead_seal` | uprobe | AEAD `seal` entry | copy a TLS record's plaintext before it is encrypted | the same limits; argument pointers |
| `probe_aead_open_enter` / `probe_aead_open_exit` | uprobe / uretprobe | AEAD `open` | copy a TLS record's plaintext after it is decrypted | the same limits |
| `probe_aead_init` / `probe_aead_cleanup` | uprobe | AEAD context init and cleanup | tie a cipher context to its socket, and forget it | context pointer |
| `probe_aead_tcp_sendmsg` / `probe_aead_tcp_recvmsg` | kprobe | `tcp_sendmsg`, `tcp_recvmsg` on the whole node | learn the socket of the records a thread sealed or will open; a map lookup for other processes | socket pointer |
| `probe_ssl_task_exit` | tracepoint | `sched:sched_process_exit` | clear an exiting thread's in-flight state | thread id |
| `probe_exec` | tracepoint | `sched:sched_process_exec` | attach SSL probes to new processes | pid, `comm` |
| `probe_lib_open_fentry` / `probe_lib_open` | fentry, kprobe fallback | `do_sys_openat2` | notice a `libssl.so*` or `libgnutls.so*` open before its first TLS call | the opened path |
| `plaintext_connect4` | cgroup connect4 | host cgroup v2 root | note the task connecting to a watched endpoint | destination IPv4 and port, pid, cgroup |
| `plaintext_sockops` | sock_ops | host cgroup v2 root | add a watched socket to the sockhash; end its stream on close | the socket 4-tuple |
| `plaintext_skmsg` | sk_msg | the plaintext sockhash | copy each send | up to 4 KB |
| `plaintext_skskb` | sk_skb `stream_verdict` | the plaintext sockhash | copy each receive | up to 64 KB |

Where in the code: the uprobe table in `honeybeepf-llm/honeybeepf-llm/src/probes/builtin/llm/mod.rs` and `gotls.rs`, the exec and libssl-open attach points in `src/probes/mod.rs`, the eBPF programs under `honeybeepf-llm/honeybeepf-llm-ebpf/src/probes/builtin/`, plaintext in `src/plaintext.rs`. If `/host/sys/fs/cgroup` is not a cgroup2 mount, the plaintext programs fall back to the agent's own `/sys/fs/cgroup` and see only the agent pod; the log names the path.

</details>

## 2. Privileges

**Container.** `readOnlyRootFilesystem: true`, `seccompProfile: RuntimeDefault`, `capabilities.drop: [ALL]`, then:

| Capability | Why |
|---|---|
| `BPF` | create the maps and load the programs |
| `PERFMON` | attach uprobes, tracepoints and fentry, and read user memory |
| `SYS_ADMIN` | the uprobe `perf_event_open`, which Ubuntu's 7.0 kernel refuses with `PERFMON` alone |
| `SYS_PTRACE` | read other processes' `/proc/<pid>/root` and `/proc/<pid>/maps` to find their libssl, at most 1,048,576 lines and 128 MB of one process's maps; with the experimental AEAD scan on, also the memory of some processes, through `process_vm_readv` ([Data handling](#3-data-handling)) |
| `DAC_READ_SEARCH` | open a TLS library whose file was deleted, through `/proc/<pid>/map_files`, when its process runs as another user. The kernel then lets the agent read any file on the node whatever its owner or mode |
| `NET_ADMIN` | create the plaintext sockhash at start, even with plaintext off; kernels before 6.9 only |
| `SYS_RESOURCE` | raise `RLIMIT_MEMLOCK`; kernels before 5.11 only |

CI loads and attaches the agent with exactly these capabilities on every kernel in the matrix (`ci/smoke.sh`).

| Setting | Value |
|---|---|
| User | uid 0: no `USER` in the image, no `runAsUser` or `runAsNonRoot` in the chart |
| `allowPrivilegeEscalation` | true in effect, because `SYS_ADMIN` is added |
| AppArmor | `Unconfined` for the agent container: Ubuntu's containerd profile blocks `/proc/<pid>/root`, and then only pods that share the agent image's libssl are recorded |
| SELinux | the runtime's default type; set `securityContext.seLinuxOptions` if your policy needs another |
| Service account token | mounted |
| `privileged`, `hostNetwork`, `hostIPC` | not set |

**Host access.**

| Access | Why |
|---|---|
| `hostPID: true` | read `/proc/<pid>` of other pods' processes for libssl discovery and pod attribution |
| host `/sys/fs/cgroup`, read-only at `/host/sys/fs/cgroup` | pod attribution and the plaintext attach point |
| `/sys/kernel/tracing`, `/sys/kernel/debug`, read-only | tracefs |
| prices ConfigMap, read-only | only when `builtinProbes.llm.prices` is set |
| synced prices ConfigMap, read-only | only when `builtinProbes.llm.priceSync.enabled` |

No host path is mounted writable.

**Kubernetes RBAC** (a ClusterRole with the chart's ServiceAccount):

| Resources | Verbs | Why | Granted |
|---|---|---|---|
| `pods` | get, list, watch | map a process to its pod | always |
| `batch/jobs` | get | find a Job's CronJob | always |
| `services` | get, list, watch | resolve plaintext providers' hosts | only with a `plaintext` provider |
| `discovery.k8s.io/endpointslices` | get, list, watch | resolve those Services to pod IPs | only with a `plaintext` provider |

No write verbs and no Secrets. With `builtinProbes.llm.priceSync.enabled`, a separate ServiceAccount runs the price sync CronJob, non-root and with no capabilities; its Role can get and patch one ConfigMap, the synced price table, and nothing else. The agent's role is cluster-wide: the agent watches only its own node's pods, but the token can read every pod spec in the cluster, including literal environment values. `watch` on services and endpointslices is granted but unused.

!!! danger "If the agent is compromised"
    These capabilities with uid 0 and `hostPID` amount to root on the node. `SYS_ADMIN` allows BPF programs that read or write any process's memory, and `SYS_PTRACE` with `hostPID` reaches every process's `/proc/<pid>/root`, including the host's own and filesystems that are not read-only; `DAC_READ_SEARCH` reads the files there whatever their owner. The agent's programs only read, but the boundary is the agent binary and image, not the kernel.

## 3. Data handling

| | |
|---|---|
| Plaintext | decrypted request and response bytes, headers such as `Authorization` included, copied into a ring buffer (8 MB for TLS, 4 MB for plaintext when on), parsed for token counts and dropped |
| Bounds | 16 KB per read, 4 KB per write and 64 KB per plaintext receive in the kernel; 8 MB of request and 16 MB of response per connection in user space; of response JSON, only the fields the agent looks up, in at most about 64 MiB while one body is read and 1 MiB for a streamed event or a stream's events merged, and JSON past that is not used; on a Managed Agents session event stream, one line of at most 1 MiB, and the running totals of at most 4,096 sessions per node |
| Exported | OTLP metrics only: request, token, latency and cost series ([labels](metrics.md)), a provider-config info series and the price table version |
| Logged | per call: model, pid, pod, latency and token counts (the request path without the query string at `debug`). With `builtinProbes.llm.callEvents` (off by default), also one [`llm_call` event](guides/call-events.md) per call: provider entry name, model, status, attempt, hop, match, operation, transport, namespace, pod, workload kind and name, latency, token counts by kind, list cost by kind or why there is none, and price table version. For a call that looks like an LLM call to a host no provider lists, once per host and workload: the host, the workload and the built-in path pattern it matched, not the path itself ([example](guides/custom-providers.md#find-the-hosts-to-add)). Never a body or key in any of them, nor any header but that host; the model, an OpenAI background call's id and a Managed Agents session's usage totals are the only values taken from a body (a session's id is kept in memory, never logged) |
| Target files | a library or executable path is resolved inside its process's root, symlinks included, so it cannot lead to a file outside it; only a regular file is opened, and its offsets are read from and its uprobes attached to that one open file |
| Network | no listening port. Outbound: the OTLP collector, the Kubernetes API, and DNS for plaintext hosts outside the cluster. The bundled collector accepts OTLP and serves its metrics on :8889 to any pod that reaches it, unless `opentelemetry-collector.networkPolicy.enabled` limits both to the agent's and Prometheus's pods (on a CNI that enforces NetworkPolicy). The bundled Prometheus scrapes its own namespace only; any pod that reaches it can query every team's spend, so limit its port 9090 with a NetworkPolicy of your own where that matters |
| Configuration | the agent takes only the ConfigMap keys the chart lists, so an edit to the ConfigMap cannot add a variable such as `LD_PRELOAD`. A user provider with no `hosts`, a host pattern matching any host (`*`, `.`) or under 3 characters, or a `model_path` not naming a model field is ignored with a warning: it would read nearly every TLS response on the node or copy any field into the `model` label |
| Disk | read-only root filesystem and host mounts; the only file written is the heartbeat in a 1 MiB in-memory `emptyDir` |
| Process memory | the agent marks itself non-dumpable at start (`PR_SET_DUMPABLE` 0), so a crash leaves no core dump of the plaintext it holds. Reading its memory while it runs (ptrace, `/proc/<pid>/mem`) already took root and every capability the agent has; it now also takes `CAP_SYS_PTRACE` |
| Parser failures | a panic while parsing one connection's data drops that connection (`honeybeepf_llm_responses_unparsed_total{reason="parser_failed"}`); the reader goes on with the rest of the node |
| Scope | every pod and host process by default; with `builtinProbes.llm.namespaces`, TLS data is copied only from the containers of pods in those namespaces, checked in the kernel by cgroup: for OpenSSL calls on entry, before the call is saved or any of its bytes read; the Go and AEAD probes check before copying a call's data. Plaintext capture is not scoped ([guide](guides/namespace-scope.md)) |

**Process memory read by the AEAD table scan.** Experimental and off by default (`BUILTIN_PROBES__LLM_AEAD`). It finds the cipher table of a BoringSSL or aws-lc built into a program such as Claude Code, which exports no TLS function.

| | |
|---|---|
| Which processes | only those whose executable file has `BoringSSL` or `AWS-LC` in its `.rodata`, checked once per file by reading the file; with `BUILTIN_PROBES__LLM_AEAD_EXECUTABLES` (e.g. `claude,codex`), only executables of those names; with `builtinProbes.llm.namespaces`, only processes in the containers of those namespaces' pods (a new pod's process waits up to 30 s for the pod watcher, then is not read) |
| Which memory | the executable's own mappings and the one zero-filled mapping right after them, read-only through `process_vm_readv`, which needs ptrace access (`SYS_PTRACE`) but not the file permissions of `/proc/<pid>/mem`. Never the heap, stacks, libraries or other mappings. Rescans read only the pages of those mappings the process wrote (`/proc/<pid>/pagemap`); without `DAC_READ_SEARCH` that file is closed to the agent for a process of another user, and its rescans read the whole of those mappings |
| How long | until a table filled at run time is found, once per executable file; its later processes are not read. Otherwise up to 20 scans per process over about 30 minutes |
| Where probes go | only at a table's functions, and only if each starts, in the executable file, checked and attached through one open copy of `/proc/<pid>/exe` (so a process cannot swap the file in between), with `endbr64` or `push rbp; mov rbp, rsp` on x86-64, or on the 4-byte grid on arm64. So a forged or chance table cannot put a probe inside an instruction, which would break every process of that file |
| Kept | the file offsets of the table's functions, logged. The bytes read are dropped |

**Which TLS traffic reaches the agent.** The uprobes fire for every TLS connection in a probed process, not only LLM calls. The kernel drops a connection's bytes once it knows its class:

| Connection | Filtered in the kernel |
|---|---|
| HTTP/1.1 to a host no provider serves, or a server-side connection | after its first request |
| other HTTP/1.1 | requests until the next POST, a GET of a stored Responses object, or a GET to a Realtime, Responses or Gemini Live WebSocket path |
| HTTP/2 | not filtered: copied to the agent, which drops what matches no provider |
| TLS that is not HTTP (databases, brokers) | copied until the client has sent two 4 KB windows that are neither HTTP/1.x nor HTTP/2 and the server has answered in neither; then dropped in the kernel for the rest of the connection |

- **Labels an app controls.** The `model` label comes from the application's JSON, and only a value of 1 to 128 printable ASCII characters is taken; the agent rebuilds its metrics at 1,500 series per instrument, at most every 10 minutes, keeping series written in the last 15 minutes; past the OpenTelemetry SDK's 2,000-series limit, new series fold into `otel.metric.overflow`.
- **Keys stay out of logs.** A test feeds fake keys in each provider's form (`Authorization: Bearer`, Gemini `?key=` and `x-goog-api-key`, Bedrock SigV4 presigned queries) and checks the logs never contain them; it covers HTTP/1.1.
- **OTLP transport.** Plaintext gRPC to a `host:port` or `http://` endpoint, the in-cluster default; TLS to `https://`, verified against `output.otlp.caSecret` or the system roots. `output.otlp.headersSecret` passes a token from a Secret. With no endpoint, nothing is exported.

The agent reads TLS plaintext on its node by design; keeping it inside the agent is the security boundary, as `SECURITY.md` states.

<details markdown>
<summary>Where in the code</summary>

Kernel-side classification in `ssl_class.rs` and `conn_filter.rs`; exported series in `honeybeepf-llm/honeybeepf-llm/src/telemetry.rs` (OTLP TLS in `otlp_tls`); the key test is `test_credentials_stay_out_of_logs` in `src/probes/builtin/llm/processor/tests.rs`. Libssl discovery is in `src/probes/discovery.rs` and pod attribution in `src/k8s.rs`.

</details>

## 4. Resource use per node

From the [benchmark](benchmark.md)'s v0.5.0 run: a 4-vCPU VM on kernel 7.0, Python clients against a local mock, plaintext capture off, no OTLP export.

| Measure | Value |
|---|---|
| Agent CPU | 0.052 CPU-seconds per 1,000 LLM calls; 0.006 at the saturating rate |
| Memory | about 4.3 MB anonymous and 25 MB file-backed RSS; PSS about 19 MB |
| BPF maps | about 22.5 MB with plaintext capture off |
| Application | −6.4% throughput at the saturating rate; p99 +0.0 to +0.9 ms at 200 requests/s |
| Chart | requests 50m CPU and 128Mi, limits 1 CPU and 1Gi |

- **Kernel memory is fixed by the map sizes**: ring buffers of 8 MB for TLS, 4 MB for plaintext when on (4 KB off), 64 KB each for exec and TLS library opens, plus hash maps of up to 65,536 entries. The extra memory with plaintext on has not been measured.
- **User-space memory is bounded per connection, not per node.** Each open connection can hold 8 MB of request and 16 MB of response (32 MB for HTTP/2, an unfinished SSE line, the usage a stream has reported so far and up to 4 KB of each request body included), freed after 5 minutes idle (an idle WebSocket after an hour, a call whose answer has not begun after 65 minutes: at most 1,024 of those, holding 64 MB together). CPU is bounded by bytes too: a response whose end is not yet known is read again whole up to about four times the response limit, a compressed one counted at its decoded size too, and once more when the connection closes; a compressed response is decoded to at most 1 MB plus 1,024 times its size; the compressed responses of one HTTP/2 connection that end together are decoded until they come to one response limit, and the rest are counted without their usage; at most 100 interim (1xx) responses and 16 KB of heads are read before an HTTP/1.1 response's body; and HTTP/2 header fields are copied once each, however often a block repeats them. Many concurrent large calls can reach the 1Gi limit and get the agent OOM-killed; applications are unaffected. Only speculative HTTP/2 buffering has a node-wide cap, 64 MB. Reading a probe target's ELF file is capped too, at 128 MB per table and 256 MB per file, so a crafted file that names gigabyte tables (sparse, so it costs no disk) is refused, not loaded. The function tables of a Go program are read 64 KB at a time and count against the same 256 MB; a program with more than 256 sections, or with more than 65,536 relocations in the sections that hold its module data, is not probed.

<details markdown>
<summary>Map sizes</summary>

The per-thread maps of in-flight SSL calls hold 10,240 entries, the connection-class map 32,768 (LRU), the process start-time and name maps 10,240 each, and the libssl-open map 4,096. With plaintext capture on, the socket, connection and connect-handoff maps hold 65,536 entries each and the endpoint map 8,192; with it off, one entry each. Sizes are in `honeybeepf-llm/honeybeepf-llm-ebpf/src/probes/builtin/` and `honeybeepf-llm/honeybeepf-llm-common/src/lib.rs`.

</details>

## 5. Failure behaviour

The agent is not a proxy, so a slow, crashed or detached agent never blocks a call. The uprobes still run in the calling thread on every `SSL_read`/`SSL_write`, so they cost CPU and latency whatever state the agent is in. If the agent falls behind, the kernel drops events at the ring buffer (`reserve_fail`) rather than slowing the application.

| Event | What happens |
|---|---|
| Crash or OOM kill | the kubelet restarts it; metrics stop until it is back; nothing is pinned, so the programs detach |
| Fatal at startup: loading the BPF object, creating a map (a missing capability, or memlock too low before 5.11), attaching the exec tracepoint | the pod goes into CrashLoopBackOff; applications are unaffected |
| One library fails to attach, no libssl yet (the agent waits), the task-exit tracepoint or library-open watch fails, plaintext capture fails | logged and skipped |
| An error after programs attach | a shutdown flag stops the reader threads and the process exits with an error line |
| The agent hangs | `/run/honeybeepf/heartbeat` is rewritten every 10 s only while every reader loop made progress in 30 s; the probes run `honeybeepf-llm --check-heartbeat`, which fails when it is 60 s old, and the kubelet restarts the agent. A reader takes at most 1,024 records a pass and beats each pass, so a busy agent keeps beating. A startup probe allows 5 minutes for the BPF load and attach |

- **Plaintext capture**, when on, also runs `connect4` on every IPv4 connect and `sock_ops` on every TCP setup on the node. On kernel 7.0 that measured about 60 ns per run, 0.6 µs per loopback connection, and no change in connection throughput.
- **Lost calls are counted**: in `honeybeepf_llm_responses_unparsed_total` by reason, and kernel-side losses in `honeybeepf_llm_events_total` ([metrics](metrics.md)), when an OTLP endpoint is set.
- Where in the code: the shutdown flag is `ShutdownOnDrop` in `HoneyBeeEngine::run` (`honeybeepf-llm/honeybeepf-llm/src/lib.rs`); the heartbeat is `src/health.rs`.

## 6. Coexistence with other eBPF tools

| Alongside | Effect |
|---|---|
| other uprobes on libssl | allowed; each library is probed once. The file on disk is unchanged, but each process's in-memory copy carries a breakpoint that a code-integrity checker can see |
| other tracepoint and kprobe tools | the kernel runs programs side by side on the same hook |
| CNIs and other cgroup programs (plaintext only) | the agent attaches multi-program through a link, so it runs alongside others, and its `sock_ops` program returns 1 so other tools' `sock_ops` replies (initial retransmit timeout, receive window) still apply; another tool's later exclusive attach at the same cgroup fails. Not tested next to a CNI. If the attach fails, plaintext stays off with a log line |
| another tool's sockmap (plaintext only) | one sockmap set per socket: a socket the agent watches cannot also be accelerated by another sockmap, and vice versa. Not tested |
| maps | the agent pins no maps and reads no other tool's maps. Any process with `CAP_SYS_ADMIN` on the node can open its maps by ID, including the TLS ring buffer |

## 7. Supply chain

| | |
|---|---|
| GitHub Actions | pinned to full commit SHAs; Dependabot proposes minor and patch updates monthly |
| Base images | build `rustlang/rust:nightly-trixie` and runtime `cgr.dev/chainguard/glibc-dynamic` (no shell or package manager; `USER 0:0` because it defaults to a non-root uid), pinned by digest, updated monthly by Dependabot. `bpf-linker` and `cargo-chef` are pinned and every build uses the committed `Cargo.lock` (`--locked`); apt packages are not pinned |
| Dependencies | `cargo audit` on every `Cargo.toml`/`Cargo.lock` change and weekly on `main`; fails on a vulnerability advisory. No `cargo deny`, and Dependabot proposes no routine Rust dependency updates |
| Scanning | Trivy on every image CI builds, the release image included before it is pushed, failing on a high or critical vulnerability that has a fix, and daily on `latest`, reported under Security; CodeQL (Rust, Python, Actions) through GitHub's default setup; OpenSSF Scorecard weekly, behind the README badge; secret scanning with push protection |
| Workflow tokens | `contents: read` by default; image and chart jobs get `packages: write`, the release job `contents: write` |
| Images | `ghcr.io/honeybee-studio/honeybeepf-llm`: `latest` and `sha-<commit>` from `main`, `X.Y.Z` and `X.Y` from release tags. The same repository holds a `buildcache` tag and the `pr-<number>` images of earlier pull requests, so deploy a release tag or digest; the release chart runs its image by digest, so the chart's signature covers the image |
| Signing | keyless cosign on every pushed image (with SBOM and provenance) and on the release chart, from 0.3.1, on the release Collector and Prometheus charts from 0.7.0, on the release binaries, and on the price table artifact and its file. [Verify](verify.md) has the commands |
| Subcharts | the Collector and Prometheus charts' upstream subchart archives must match the sha256 in each chart's `subcharts.sha256` (`ci/check-subcharts.sh`), on every pull request and in the release before the charts are packaged and signed; nothing proposes subchart updates |
| Binary files | `ci/check-binary-provenance.sh` requires a sha256 and a regeneration command for every binary fixture |

<details markdown>
<summary>Workflow token details</summary>

The image-publish job in `docker-publish.yml` and the image and chart jobs in `release.yml` raise the token to `packages: write`, and the GitHub release job in `release.yml` to `contents: write`; these jobs and the binaries' sign job, which runs only for a release and builds nothing, get `id-token: write` for signing. So does the publish job in `prices.yml`, with `packages: write`; it builds nothing either, and the job that runs cargo to check the table has only `contents: read`, as does the release job that downloads the Collector and Prometheus subcharts and packages the charts the chart job pushes; the docs deploy and Scorecard jobs get it to publish to GitHub Pages and to the Scorecard API. Pull requests push no image: the image-publish job runs only on `main`, so no pull request job gets `packages: write` or `id-token: write`. A pull request runs its own copy of the workflow, though, so anyone who can push a branch in the repository could add that back and change the shared build cache. Release builds do not read it: a release builds the image once to test, using a cache only that run writes, then again for the push. The image smoke test, which runs the new image privileged, runs in jobs with no registry login and no write or signing token.

</details>

## 8. Known gaps

| Gap | Section |
|---|---|
| A compromised agent has root-level access to the node, including host files through `/proc/<pid>/root` | [2](#2-privileges) |
| The service account can read every pod spec in the cluster, not only its node's | [2](#2-privileges) |
| The agent container runs AppArmor-unconfined; no narrower profile is provided | [2](#2-privileges) |
| HTTP/2 in probed processes, and the first bytes of non-HTTP TLS, reach the agent's memory unfiltered | [3](#3-data-handling) |
| User-space memory has no node-wide cap, so heavy concurrent traffic can OOM-kill the agent | [4](#4-resource-use-per-node) |
| Images before 0.3.1 are not signed | [7](#7-supply-chain) |
