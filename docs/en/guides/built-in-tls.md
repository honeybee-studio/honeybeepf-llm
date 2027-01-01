# Programs with built-in TLS

!!! warning "Experimental"
    Off by default and may change. Tested against a mock server with Claude Code (Bun) on a VM, with AES-128-GCM, AES-256-GCM and ChaCha20-Poly1305, and in k3s pods. Not yet tested on arm64. See [experimental features](../experimental.md).

Some programs carry their own TLS library and export no TLS function, so the usual probes see none of their calls: Bun builds such as Claude Code and OpenCode (BoringSSL), and Rust programs on rustls with aws-lc such as Codex, Goose and services on the [official Anthropic Rust SDK](#anthropic-rust-sdk). With this setting the agent also probes the cipher those libraries encrypt each TLS record with.

Claude Code is recorded. Newer versions may send some requests to `/v1/messages/threads/<id>/messages`: one is recorded if its answer reports tokens as Messages does, and otherwise counted in [`honeybeepf_llm_responses_unparsed_total`](../metrics.md#calls-seen-but-not-recorded). We have not seen such a request yet (checked with 2.1.358). Codex is recorded, over its WebSocket and its HTTP fallback, when it runs on rustls, as with `SSL_CERT_FILE` set; otherwise it uses a static OpenSSL that is not probed yet ([#323](https://github.com/honeybee-studio/honeybeepf-llm/issues/323)). If Claude Code is all you need to cost, its own OpenTelemetry export (`CLAUDE_CODE_ENABLE_TELEMETRY=1`) reports its tokens and cost without this setting.

```yaml
builtinProbes:
  llm:
    aead: true
```

Outside Kubernetes, set `BUILTIN_PROBES__LLM_AEAD=true`. The scan runs on the executables the executable probes look at, so it needs `builtinProbes.llm.executables` (on by default); with it off, the agent warns and the AEAD probes stay off.

To read the memory of named programs only, list them (an extension is ignored, so `claude` matches `claude.exe`):

```yaml
builtinProbes:
  llm:
    aead: true
    aeadExecutables: [claude, codex]
```

Outside Kubernetes: `BUILTIN_PROBES__LLM_AEAD_EXECUTABLES=claude,codex`.

A name is compared with the file the process runs (the target of `/proc/<pid>/exe`), not with a symlink to it or the command typed, so a program installed under another name is left out. An empty list finds it by the library alone.

## Anthropic Rust SDK

The official Rust SDK (the `anthropic` crate) uses rustls with aws-lc by default, and compiles aws-lc with the C compiler of the build image. Checked with `anthropic` 0.2.0 (`aws-lc-sys` 0.46.0), release builds on x86-64, calling a mock server on Linux 7.0, streaming and not:

| Build | `aead` off | `aead` on | [Coverage](coverage.md) |
|---|---|---|---|
| Default features, built on Ubuntu 24.04 (GCC 13.3) | not recorded | recorded, except the first calls (see [Limits](#limits)) | `other` |
| Default features, built on `rust:bookworm` (Debian 12, GCC 12.2) | not recorded | not recorded: its tables are skipped (see Function starts in [Limits](#limits)) | `other` |
| `native-tls` in place of `rustls`, built on either | recorded | not checked | `hooked` |

To have its calls recorded without experimental probes, build it with `native-tls`, which uses the shared `libssl` of the image:

```toml
anthropic = { version = "0.2", default-features = false, features = ["managed-agents", "log", "native-tls"] }
```

## How it works

1. The agent first reads the executable file of each new process, and of each running one when it starts. Only a file with BoringSSL or aws-lc in its read-only data (and, if set, one of the listed names) goes on. For those it reads the memory of the program's own data, not its heap, for the library's table of cipher functions; with [`namespaces`](namespace-scope.md), only of processes in those pods. A table is found by its sizes (key, nonce, tag) followed by pointers into the program's code, so no symbols are needed.
2. It attaches uprobes to the table's encrypt (`seal`) and decrypt (`open`) functions. Other processes of the same program use the same probes. A table comes from process memory, so each function must also start where the file shows one (`endbr64` or `push rbp; mov rbp, rsp` on x86-64); otherwise the table is skipped.
3. Kprobes on `tcp_sendmsg` and `tcp_recvmsg` tie each record to its TCP connection, so the call gets the same connection and pod as any other.

Some tables are filled when the first connection uses their cipher, so a process is scanned again until one shows, for at most about half an hour; after that, later processes of the same program are not read at all. The first scan of a program reads its data, about 60 ms for a 240 MB binary; later scans read only the pages the process wrote, a few milliseconds each. What is read, and for how long, is in the [security review](../security-review.md#3-data-handling).

## Limits

| Limit | Effect |
|---|---|
| TLS 1.3 only | A connection over TLS 1.2, such as through an old TLS-inspecting proxy, is not recorded. Provider endpoints use TLS 1.3. |
| The first process of a program on a node | Its cipher table is filled by its first TLS connection, so the probes attach after that connection opened, and calls on it are lost: the first one or two over HTTP/1.1, or every call over HTTP/2, which keeps one connection for many calls (Deno, Rust clients, gRPC), until the program opens a new one. A program that makes one call and exits is not recorded. Later processes of the same program are recorded from their start, except a call made at once: with the Anthropic Rust SDK the first call was lost when made right at the start, and recorded when made 50 ms later. |
| TCP kprobes | Once a table is found, every TCP send and receive on the node runs one map lookup. |
| Function starts | On x86-64, a library built without both CET and frame pointers starts its functions otherwise, so its tables are skipped (debug log). GCC on Debian 12, as in `rust:bookworm`, builds without CET by default. |
| Coverage metric | Pods of these programs still count as `tls="other"` in [coverage](coverage.md). |
| A scan that cannot read a process | It is logged at info level (`AEAD scan of PID … not done: …`) and that process is not recorded. Before 0.7.0 the agent could not read a process of another user with the chart's capabilities, so Claude Code running as a non-root user was not recorded. |
