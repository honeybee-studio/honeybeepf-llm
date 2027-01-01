<!-- translated from docs/en/quickstart.md, git blob a0e565dee7f5 -->

# クイックスタート { #quickstart }

!!! note ""
    このページは英語の原文を翻訳したものです。内容が異なる場合は[英語の原文](https://honeybee-studio.github.io/honeybeepf-llm/quickstart/)が正しい内容です。

クラスター上のすべての Pod の LLM 呼び出しを、数分で確認できます。この手順ではエージェントだけをインストールし、そのログで呼び出しを確認します。[インストール](install.md)では、Prometheus、OpenTelemetry Collector、Grafana のコストダッシュボードも追加します。

## 始める前に { #before-you-start }

- ノードで Linux 5.10 以降、または RHEL 8.10、9.6、9.7 のカーネルが動いている Kubernetes クラスター。
- `kubectl` と Helm 3。
- Python、Node.js、Go、curl など、OpenSSL を使うプログラムから HTTPS で LLM プロバイダーを呼び出す Pod。LLM のトラフィックがまだない場合は、代わりに[デモ](demo.md)を実行してください。
- GKE Autopilot と EKS Fargate はサポートしていません。Autopilot はエージェントに必要なホストへのアクセスをブロックし、Fargate は DaemonSet を実行しません。
- クラスターが Pod Security を強制している場合、エージェントの Namespace には `privileged` レベルが必要です。Namespace を作成したら、ラベルを付けてください: `kubectl label namespace honeybeepf pod-security.kubernetes.io/enforce=privileged`。

## 1. エージェントをインストールする { #1-install-the-agent }

```bash
kubectl create namespace honeybeepf
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm -n honeybeepf
```

このチャートは、DaemonSet としてノードごとに 1 つのエージェント Pod を実行します。アプリやその SDK、API キーは変更不要です。

## 2. 呼び出しを確認する { #2-watch-the-calls }

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

LLM 呼び出し 1 件につき 1 行が出力され、モデル、トークン数、呼び出し元の Pod、定価でのコストが含まれます。

```
LLM SUCCESS | PID: 23326 | Model: claude-sonnet-4-5 | Transport: tls | Latency: 0.01s | Tokens: 1900 (Prompt: 1500, Compl: 400, Cache read: 0, Cache write: 0) | Pod: team-b/support-bot-5cc7dbd5d8-gl8nx | List cost: $0.0105
```

`List cost` はプロバイダーの定価 ([独自の価格](guides/prices.md)を設定した場合はその価格) で計算した推定値で、[請求書の金額ではありません](cost.md#comparing-with-your-bill)。`no price known` は、エージェントがその呼び出しの価格を持っていないという意味で、無料だったという意味ではありません。

このコマンドは、最大 50 ノードまで、すべてのノードのエージェントを追います。それより大きいクラスターでは `kubectl` がその旨のエラーを出して停止するので、`--max-log-requests` を増やしてください。

`LLM FAILED/ERROR` はトークンが返らなかった呼び出しで、HTTP ステータスが付きます。`LLM UNPARSED` はエージェントが検出したものの記録できなかった呼び出しで、[理由](troubleshooting.md#calls-are-seen-but-not-recorded)が付きます。`attach_failed` は、エージェントがプローブを取り付けられなかったライブラリまたはプログラムを示します。行がまったく出力されない場合は、[トラブルシューティング](troubleshooting.md)を参照してください。

## 3. 次のステップ { #3-next }

- [メトリクスを Prometheus に送り、コストダッシュボードを開く](install.md)。
- [どのワークロードを観測できているかを確認する](guides/coverage.md)。
- [呼び出しの価格の計算方法を確認し](cost.md)、[独自の価格を追加する](guides/prices.md)。

削除するには次のコマンドを実行します。

```bash
helm uninstall honeybeepf-llm -n honeybeepf
kubectl delete namespace honeybeepf
```
