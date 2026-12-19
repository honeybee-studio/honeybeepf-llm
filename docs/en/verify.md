# Verify the image, chart and binaries

Images built from `main`, release images, the release charts and the release binaries are signed with keyless [cosign](https://docs.sigstore.dev/cosign/) by the GitHub Actions workflow that built them, and the images carry an SBOM and build provenance.

- The first fully signed release is 0.3.1; the 0.3.0 chart and images published before signing started are not signed.
- The signatures are stored in cosign 3's bundle format, so use cosign 3 or later: cosign 2 reports `no signatures found`.

To check a release before installing it, set `V` to its version. A release is signed by the release workflow run for its tag, so the check names that exact identity: a signature from another workflow or ref of the repository, such as the image build that runs on every push to `main`, does not pass.

```bash
V=X.Y.Z
WORKFLOWS=https://github.com/honeybee-studio/honeybeepf-llm/.github/workflows
ISSUER=https://token.actions.githubusercontent.com
cosign verify ghcr.io/honeybee-studio/honeybeepf-llm:$V \
  --certificate-identity "$WORKFLOWS/release.yml@refs/tags/v$V" --certificate-oidc-issuer "$ISSUER"
for CHART in honeybeepf-llm honeybeepf-llm-otel-collector honeybeepf-llm-prometheus; do
  cosign verify ghcr.io/honeybee-studio/charts/$CHART:$V \
    --certificate-identity "$WORKFLOWS/release.yml@refs/tags/v$V" --certificate-oidc-issuer "$ISSUER"
done
docker buildx imagetools inspect ghcr.io/honeybee-studio/honeybeepf-llm:$V --format '{{ json .SBOM }}'
```

From 0.7.0 the release chart runs its image by digest (`image.digest`), so a verified chart also pins the image it runs; `helm template` shows `honeybeepf-llm:$V@sha256:…`. Setting `image.tag` runs that tag instead.

From 0.7.0 each release also publishes the bundled Collector and Prometheus charts, `honeybeepf-llm-otel-collector` and `honeybeepf-llm-prometheus`, at the same version and signed by the same run. Releases before 0.7.0 have only the `honeybeepf-llm` chart, so check that one alone.

## Binaries

From v0.4.0, each release archive has a `.sigstore.json` bundle next to it, signed by the binaries workflow that the release run calls:

```bash
NAME=honeybeepf-llm-$V-linux-amd64.tar.gz
curl -LO https://github.com/honeybee-studio/honeybeepf-llm/releases/download/v$V/$NAME.sigstore.json
cosign verify-blob $NAME --bundle $NAME.sigstore.json \
  --certificate-identity "$WORKFLOWS/binaries.yml@refs/tags/v$V" --certificate-oidc-issuer "$ISSUER"
```

## Price table

When the built-in price table changes on `main`, the prices workflow publishes it as `ghcr.io/honeybee-studio/prices`, tagged with the version the agent gives that table (`<newest checked date>.<hash>`) and `latest`, with no agent release. That workflow on `main` signs the artifact, and the file itself with a signature bundle next to it, so the file you pulled can be checked as it is:

```bash
oras pull ghcr.io/honeybee-studio/prices:latest   # writes prices.json and prices.json.sigstore.json
cosign verify-blob prices.json --bundle prices.json.sigstore.json \
  --certificate-identity "$WORKFLOWS/prices.yml@refs/heads/main" --certificate-oidc-issuer "$ISSUER"
```

The [security review](security-review.md#7-supply-chain) covers the rest of the supply chain: pinned actions, the dependency audit and how binary files in the repository are checked.
