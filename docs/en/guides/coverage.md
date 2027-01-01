# Find the workloads that are not seen

A workload with no recorded calls may make none, or may make calls the agent cannot read. A log line and a metric tell them apart, both in Kubernetes builds.

## In the log

The agent names each workload in which it found no TLS it can read, once, at `info`. A workload whose TLS it recognizes but cannot read (`openssl_not_hooked`, `go`, `java`) gets a line of its own; those without a TLS library the agent can read (`other`) share one line per scan, since most of them, such as a cache or a static web server, make no TLS calls:

```
LLM COVERAGE | Workload: team-a/Deployment/chat-java | Pods: 2 | TLS: java | TLS calls not readable: no probe for Java's own TLS (JSSE) | See https://honeybee-studio.github.io/honeybeepf-llm/guides/coverage/#what-to-do-about-each
LLM COVERAGE | TLS: other | 2 workloads with no TLS library the agent can read: team-a/Deployment/redis, team-a/Deployment/web | rustls, one built into the program, or no TLS at all | See https://honeybee-studio.github.io/honeybeepf-llm/guides/coverage/#what-to-do-about-each
```

Neither line says that a workload calls an LLM: the agent cannot know that. `TLS` has the values of the table below, and `Pods` counts the pods on that agent's node.

- A workload is named when two scans in a row, a minute apart, find it not readable, so a pod that is still loading its TLS library is not.
- Each agent names a workload once per `TLS` value, and again after the agent restarts. For a bare pod or a Job, a new name that differs only in its generated suffix counts as the same workload.
- One scan logs at most 10 workloads with a line of their own and counts the rest, which the next scans name. The `other` line names at most 10 and ends with how many more there are; those are not named later, but the metric lists them all.
- A workload with at least one readable pod on the node is not named, and neither is the agent itself. The metric still counts those pods.

## In the metrics

`honeybeepf_llm_tls_coverage_pods` (gauge, Kubernetes builds) counts the pods on each node by whether the TLS probes can read their calls, so a workload with no recorded calls can be told apart from one the agent cannot see. Labels: `target_namespace`, `target_workload_kind`, `target_workload_name` and `tls`. Every minute the agent looks at each pod's processes and counts the pod under its best one:

| `tls` | The pod has a process that |
|---|---|
| `hooked` | maps a libssl, or runs an executable (built-in OpenSSL or Go `crypto/tls`), that the probes are attached to |
| `openssl_not_hooked` | maps a libssl, libgnutls or netty-tcnative the probes are not attached to (the attach failed or has not run yet) |
| `go` | is a Go executable the probes are not attached to (Go before 1.20, or no `crypto/tls` linked in) |
| `java` | runs a JVM (JSSE is not hooked) |
| `other` | none of the above: rustls, a TLS library linked in statically, or no TLS at all |

A workload that is gone reads 0 for one scan (60 s), then its series is dropped, so finished Jobs and bare pods do not stay in Prometheus. Workloads whose calls the agent cannot see:

```promql
sum by (target_namespace, target_workload_name, tls) (honeybeepf_llm_tls_coverage_pods{tls!="hooked"}) > 0
```

## What to do about each

| `tls` | What you can do |
|---|---|
| `openssl_not_hooked` | Check the agent log on that node for an attach error. A pod that started a moment ago is attached within a minute. |
| `go` | Go before 1.20 is not supported: a build with Go 1.20 or later is seen. |
| `java` | JSSE is not supported yet. |
| `other` | Programs with a built-in BoringSSL or aws-lc, such as Claude Code, are seen with the experimental [AEAD probes](built-in-tls.md), but still count as `other` here. Other statically linked TLS is not supported yet. A pod that calls a model server over plain HTTP is seen once that server is a [plaintext provider](plaintext.md). |
