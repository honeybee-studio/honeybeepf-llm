# FAQ

## Do I have to change my apps?

No. Apps keep calling the provider directly with their own SDKs and keys. There is no base URL to change, no library to import and nothing to redeploy. See [How it works](how-it-works.md).

## Does it sit in the request path or slow my calls down?

No. The agent reads copies of the TLS buffers on the node; requests go to the provider exactly as before, and nothing waits for the agent. The TLS probes run in the calling thread on each TLS read and write, and small hooks run on every file open, process start and exit on the node; both add a little CPU and latency there. That cost, the agent's own CPU and memory, and the effect on throughput under load are measured in the [overhead benchmark](benchmark.md); the kernels it runs on are under [What does it need on the nodes?](#what-does-it-need-on-the-nodes)

## Does it read my prompts and API keys?

The probes copy the decrypted bytes of each call into the agent's memory on the node, as any TLS-reading tool must. The agent parses them for the usage fields and drops them: prompts, responses, API keys and headers other than the host name are never exported or logged. The [security review](security-review.md#3-data-handling) says what is exported and logged, field by field.

## Is an agent that reads plaintext on every node a risk?

It is a trust decision, as with any node-level monitoring or security agent: with its privileges it could read the memory of any process on its node. What it does with that is narrow: it exports metrics only, logs no body, no key and no header but the host name, and opens no listening port. Its images and charts (from 0.3.1) and release binaries (from 0.4.0) are signed with keyless cosign, and the images carry an SBOM and build provenance, so you can check what you run ([Verify](verify.md)). The [security review](security-review.md) lists every hook, privilege and known gap.

## How accurate are the numbers?

Token counts are the provider's own: the agent reads the usage fields of each response, cache and reasoning tokens included, and every change to the agent is checked against recorded provider responses ([Accuracy check](accuracy.md)). Cost is an estimate: those tokens multiplied by a dated price table, which you can overlay with your contract prices ([Cost and prices](cost.md)). Without your prices it is list price before credits and discounts, so it is not the amount on your bill: [Comparing with your bill](cost.md#comparing-with-your-bill) says what to compare it with, and a check against real billing data is still open ([#94](https://github.com/honeybee-studio/honeybeepf-llm/issues/94)). Calls the agent saw but could not read are counted, with a reason, rather than dropped silently.

## Which providers, languages and protocols does it cover?

OpenAI, Anthropic, Gemini, Bedrock, Azure OpenAI, Vertex AI, Meta and many OpenAI-compatible APIs, from Python, Node.js, Go, curl and anything else using OpenSSL or GnuTLS, over HTTP/1.1 and HTTP/2 with streaming, and OpenAI Realtime, Responses and Gemini Live over a WebSocket. Not yet: Java, NSS, Go before 1.20, other WebSocket APIs and HTTP/3; rustls and a BoringSSL or aws-lc built into the program (Claude Code, Codex) only with the experimental [built-in TLS probes](guides/built-in-tls.md). The full matrix is in [What is supported](providers.md), and [a metric](guides/coverage.md) lists the workloads in your cluster that are not seen.

## What does it not see?

Anything that does not run on a node with the agent: calls made with the same key from laptops, CI runners outside the cluster or other clusters, and hosted coding agents that run on their vendor's servers. A Claude Managed Agents session runs its model calls on Anthropic's side; the agent records what the session's running totals grew by, only as they reach a pod on the node, in the create response and on the session's event stream ([Managed Agents sessions](metrics.md#managed-agents-sessions)). On the node, programs on a TLS stack it does not probe yet are not seen (see the answer above), and [a metric](guides/coverage.md) flags the workloads that may be among them.

## We already run an LLM gateway such as LiteLLM. Do we need this?

A gateway is the better tool for what happens in the call path: refusing calls over a budget, routing and failover, caching, and holding provider keys so apps never see them. The agent only records, off the call path, so it cannot stop a call; it also sees the calls that go around the gateway, such as direct SDK calls, and coding agents such as Claude Code with the experimental [built-in TLS probes](guides/built-in-tls.md), and labels each with the pod that made it, with no change to the apps. The two work together: list an in-cluster gateway as a [provider](guides/custom-providers.md) with `gateway: true` (and `plaintext` if apps reach it over plain HTTP), and the app's call to it is recorded under the app's pod with `hop="gateway"`, which the dashboard's totals leave out so each call counts once ([Calls through a gateway](cost.md#calls-through-a-gateway)).

## Why not use the providers' usage dashboards?

They split spend by project, workspace, API key or user: the identity that made the call, not the workload; splitting by workload there means a key or project per workload, or tags on every call. When several services share a key, or agents in CI run under one service account, they cannot say which namespace or pod spent it. The agent labels each call with its namespace, pod and owning workload; the provider's own data stays the bill to check against.

## Can it stop runaway spend?

Not by itself: it is not in the call path, so it records a call but cannot refuse it. The chart ships Prometheus alert rules on a daily USD budget per namespace that you set: `LLMSpendPaceOverBudget` fires when the last hour's rate would pass it within a day, `LLMSpendOverBudget` when the last 24 hours did, and `LLMSpendSpike` when an hour costs several times the same hour yesterday ([Alerts](alerts.md)). Route them to your Alertmanager, and use the provider's spend limits or a gateway to refuse calls.

## Should we use token counts to rank teams?

We would not. The agent is built for cost allocation: which namespace, workload and model spends, for showback, budgets and finding waste such as missed prompt caching. It labels calls by pod and workload, not by person, and token volume says little about the value of the work: a ranking by tokens rewards spending more.

## What does it need on the nodes?

Linux 5.10 or later, or a RHEL 8.10, 9.6 or 9.7 kernel, with BTF, on x86-64 or arm64. The agent is not a privileged container, but it reaches the whole node: it shares the host PID namespace (`hostPID`) and adds `BPF`, `PERFMON`, `SYS_ADMIN`, `SYS_PTRACE` and `DAC_READ_SEARCH` (and `NET_ADMIN` and `SYS_RESOURCE` on older kernels), with which it can read the memory of any process and any file on the node. Each one is explained in [Install](install.md#permissions-and-resources) and the [security review](security-review.md#2-privileges). It runs on Linux nodes only, and not where DaemonSets with these settings are refused, such as EKS Fargate and GKE Autopilot.

## Does it work without Kubernetes?

Yes, as a binary on a Linux host, built without the `k8s` feature; the metrics then carry no namespace, pod or workload labels. See [Run without Kubernetes](run-binary.md).

## Where do I report a bug or ask for a provider?

In [GitHub Issues](https://github.com/honeybee-studio/honeybeepf-llm/issues).
