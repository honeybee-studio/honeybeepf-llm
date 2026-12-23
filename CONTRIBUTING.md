# Contributing to honeybeepf-llm

First off, thank you for considering contributing to honeybeepf-llm! It's people like you that make honeybeepf-llm such a great tool.

## Code of Conduct

This project and everyone participating in it is governed by our [Code of Conduct](CODE_OF_CONDUCT.md). By participating, you are expected to uphold this code.

## How Can I Contribute?

### Reporting Bugs

Before creating bug reports, please check the existing issues as you might find out that you don't need to create one. When you are creating a bug report, please include as many details as possible:

- **Use a clear and descriptive title** for the issue to identify the problem.
- **Describe the exact steps which reproduce the problem** in as many details as possible.
- **Provide specific examples to demonstrate the steps**.
- **Describe the behavior you observed after following the steps** and point out what exactly is the problem with that behavior.
- **Explain which behavior you expected to see instead and why.**
- **Include your environment details** (OS, kernel version, etc.)

### Suggesting Enhancements

Enhancement suggestions are tracked as GitHub issues. Create an issue and provide the following information:

- **Use a clear and descriptive title** for the issue to identify the suggestion.
- **Provide a step-by-step description of the suggested enhancement** in as many details as possible.
- **Provide specific examples to demonstrate the steps**.
- **Describe the current behavior** and **explain which behavior you expected to see instead** and why.
- **Explain why this enhancement would be useful** to most honeybeepf-llm users.

### Pull Requests

1. Fork the repo and create your branch from `main`.
2. If you've added code that should be tested, add tests.
3. If you've changed APIs, update the documentation.
4. Ensure the test suite passes.
5. Make sure your code follows the existing code style.
6. **Run the pre-PR checklist below** before submitting.
7. Issue that pull request!

### Pre-PR Checklist

Before submitting a pull request, run these from the `honeybeepf-llm/` directory (they need Linux, nightly and bpf-linker; see [Build from source](docs/en/build.md)):

```bash
# Format code
make fmt

# Check formatting (CI will fail if this fails)
make fmt-check

# Run linter
make lint

# Run tests
make test
```

All checks must pass before your PR can be merged.

### Binary Files

Reviewers can't read binary files in a pull request diff. When you add one (for example a compressed
test fixture), put it in a `testdata/` directory and add a row
`| <file name> | <sha256> | <command that regenerates it> |` to the `README.md` in the same directory.
Read it only from test code: a `#[cfg(test)]` module, a `#![cfg(test)]` file, or a crate's `tests/`.
CI runs `ci/check-binary-provenance.sh`, which fails when a binary file (git's binary check, any NUL
byte, or invalid UTF-8) is outside `testdata/`, has no such row or a different sha256, or when a build
or deploy file (`build.rs`, `Cargo.toml`, Dockerfiles, workflows, charts, ...) or non-test Rust code
mentions `testdata` or a binary file's name. Only the files listed one by one in the script's `allowlist`
(today the documentation images under `docs/images/` and `docs/assets/`) need no row; add a new documentation
image there as its own line. Run `bash ci/check-binary-provenance.sh` (bash 4.4+) before you push.

## AI Tooling Policy

This policy is adapted from the Kubernetes project's
[AI Guidance](https://www.kubernetes.dev/docs/guide/pull-requests/#ai-guidance).

Using AI tools (e.g., LLM-based code assistants) to help prepare contributions
is acceptable, but as the author you are solely responsible for understanding
every change you submit. The following rules apply:

- **Disclose AI assistance.** If you used AI tools in preparing your PR, you
  must state this clearly in the PR description.
- **No AI as co-author.** Do not list AI tooling as a co-author, co-sign
  commits using an AI tool, or use `Assisted-by:`, `Co-developed-by:`, or
  similar commit trailers that credit an AI.
- **Keep AI-assisted PRs small and reviewed.** AI tools may draft code, commit
  messages and PR descriptions, and the maintainers use them for their own PRs
  too. Keep each PR to one reviewable change; a large AI-generated PR that its
  author has not reviewed line by line will be closed.
- **Review before you submit.** Do not leave the first review of AI-generated
  changes to the reviewers. Verify the changes yourself (code review, local
  testing, etc.) before opening the PR. Reviewers may ask questions about any
  AI-assisted change, and if you cannot explain why it was made, the PR will
  be closed.
- **Respond to review comments yourself.** When responding to review comments,
  you must do so without relying on AI tools. Reviewers want to engage
  directly with you, not with generated responses. If you do not engage
  directly with reviewers, the PR will be closed.

## Development Setup

### Prerequisites

- Rust nightly with `rust-src`, and `bpf-linker` 0.10.3 (see [Build from source](docs/en/build.md))
- Linux kernel 5.10+, or a RHEL 8.10 / 9.6 / 9.7 kernel (see [Install](docs/en/install.md))
- bpf-linker for eBPF compilation

### Building

```bash
make build
```

### Running Tests

```bash
make test
```

### Fuzzing

Most parsers of other processes' data have [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets in
`honeybeepf-llm/fuzz`: `h2_frames`, `hpack`, `chunked` and `usage` for `honeybeepf-llm-core`, and `maps`, `gotls`,
`response_json` and `h1_response` for the agent. CI runs each for a minute when they or the parsers change, and for ten
minutes weekly, with a memory and a time limit per input. The targets build the agent, so they need `bpf-linker` and
`rust-src` too. To run one locally:

```bash
cargo install cargo-fuzz --locked
cd honeybeepf-llm
mkdir -p fuzz/corpus && cp -r fuzz/seeds/. fuzz/corpus/
ASAN_OPTIONS=quarantine_size_mb=16 cargo +nightly fuzz run h1_response -- \
  -max_total_time=60 -rss_limit_mb=512 -malloc_limit_mb=128 -timeout=10
```

A new parser that reads untrusted bytes should get a target there too.

### Releasing

The agent, its image and the three charts share one version.

1. In a PR, set the same `X.Y.Z` in `honeybeepf-llm/honeybeepf-llm/Cargo.toml` (`version`) and the `Chart.yaml`
   of `charts/honeybeepf-llm`, `charts/honeybeepf-llm-otel-collector` and `charts/honeybeepf-llm-prometheus`
   (`version` and `appVersion`), and in the helm commands of `README.md`, `docs/en/guides/logs.md` and
   every `docs/*/install.md` and `docs/*/alerts.md` (`--version X.Y.Z`), the release each install guide names (`vX.Y.Z`), and the dashboard links in `docs/en/grafana/README.md` (`blob/vX.Y.Z`). CI runs `ci/check-version.sh` on every PR.
2. Right after it merges, tag that commit on `main` and push the tag: `git tag vX.Y.Z && git push origin vX.Y.Z`.
   Until the tag's image exists, the chart on `main` points at an image tag that is not there yet.
3. `release.yml` checks that the tag matches these files and that neither the image nor a chart version exists,
   then pushes the image as `X.Y.Z` and `X.Y` (linux/amd64 and linux/arm64), pushes the three charts to
   `oci://ghcr.io/honeybee-studio/charts`, the agent chart with its Artifact Hub metadata
   (`charts/artifacthub-repo.yml`, as the `artifacthub.io` tag), and creates a GitHub release whose notes group merged PRs by label
   (`.github/release.yml`). An existing image or chart version is never overwritten: if a later job fails, use
   "Re-run failed jobs"; to redo a release, cut the next patch version.

`main` publishes only the image tags `latest` and `sha-<short>`. The chart's default image tag is its `appVersion`.

## Styleguides

### Git Commit Messages

- Use the present tense ("Add feature" not "Added feature")
- Use the imperative mood ("Move cursor to..." not "Moves cursor to...")
- Limit the first line to 72 characters or less
- Reference issues and pull requests liberally after the first line

### Rust Styleguide

- Follow the [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/)
- Run `cargo fmt` before committing
- Ensure `cargo clippy` passes without warnings

## Project Governance

honeybeepf-llm is maintained by the core team listed in the README. Decisions about the project direction are made through:

1. **GitHub Issues** - For feature requests and bug reports
2. **Pull Requests** - For code contributions
3. **[Discussions](https://github.com/honeybee-studio/honeybeepf-llm/discussions)** - For questions and broader conversations about the project

All contributions are welcome, and maintainers will review and provide feedback on all submissions.

For additional details, review the [Governance Model](GOVERNANCE.md).

## License

By contributing, you agree that your contributions will be licensed under the [Apache License 2.0](LICENSE).

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you shall be licensed as above, without any additional terms or conditions.
