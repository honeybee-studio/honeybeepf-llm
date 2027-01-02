<!-- translated from docs/en/install.md, git blob d5c2cdf15cce -->

# インストール { #install }

!!! note ""
    このページは英語の原文を翻訳したものです。内容が異なる場合は[英語の原文](https://honeybee-studio.github.io/honeybeepf-llm/install/)が正しい内容です。

[クイックスタート](quickstart.md)ではエージェントだけをインストールし、そのログで呼び出しを確認します。このページでは、メトリクスのパイプラインと合わせてインストールします。エージェントが OpenTelemetry メトリクスを Collector に送り、Prometheus がそれをスクレイプし、[Grafana ダッシュボード](grafana/README.md)が Prometheus から読み取ります。

## エージェント、Collector、Prometheus { #agent-collector-and-prometheus }

ノードで Linux 5.10 以降、または RHEL 8.10 / 9.6 / 9.7 のカーネルが動いている Kubernetes クラスター、`kubectl`、Helm 3 が必要です。以下の手順では、最新リリースの v0.7.0 を、同梱の Prometheus および OpenTelemetry Collector と一緒にインストールします。リリースごとに 3 つのチャートがそのリリースのバージョンで `oci://ghcr.io/honeybee-studio/charts` に公開されるため、3 つすべてに同じ `--version` を指定してください。

GKE Autopilot と EKS Fargate はサポートしていません。Autopilot はエージェントに必要なホストへのアクセスをブロックし、Fargate は DaemonSet を実行しません。クラスターが Pod Security を強制している場合、エージェントの Namespace には `privileged` レベルが必要です。Namespace を作成したら、ラベルを付けてください: `kubectl label namespace honeybeepf pod-security.kubernetes.io/enforce=privileged`。

```bash
kubectl create namespace honeybeepf
helm install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317
```

LLM 呼び出しを発生と同時に確認します。

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

このコマンドは、最大 50 ノードまで、すべてのノードのエージェントを追います (それより多い場合は `--max-log-requests` を増やしてください)。各種類の行の意味は[クイックスタート](quickstart.md#2-watch-the-calls)にあります。

```
[pod/honeybeepf-llm-9xpjt/honeybeepf-llm] 2026-12-31T09:09:35.286973Z  INFO honeybeepf_llm::probes::builtin::llm::processor::background: LLM SUCCESS | PID: 23326 | Model: claude-sonnet-4-5 | Transport: tls | Latency: 0.01s | Tokens: 1900 (Prompt: 1500, Compl: 400, Cache read: 0, Cache write: 0) | Pod: team-b/support-bot-5cc7dbd5d8-gl8nx | List cost: $0.0105
```

同梱の Prometheus は、`honeybeepf` Namespace 内の `honeybeepf-llm-prometheus-server` Service (ポート 80) です。クエリの例は[メトリクスリファレンス](metrics.md)に、コストダッシュボードの読み込み方は[Grafana ダッシュボード](grafana/README.md)にあります。

この Prometheus はエージェントチャートの ConfigMap `honeybeepf-llm-alert-rules` から[アラートルール](alerts.md)を読み込むため、エージェントチャートに設定した予算やその他の `alerts.*` の値がここに反映されます。ただし、両方のチャートが同じ Namespace にある場合に限ります (0.6.0 より後のチャート)。

### Namespace ごとのコストを見る { #see-the-cost-per-namespace }

最初の呼び出しから約 3 分後 (新しい系列は 90 秒間 [0 から始まり](metrics.md#a-new-series-starts-at-0)、エージェントは 30 秒ごとにエクスポートし、Prometheus は 1 分ごとに収集します)、同梱の Prometheus に、呼び出し元 Namespace ごとの直近 1 時間の推定 USD を問い合わせます。ポートを転送し、実行したままにしておきます。

```bash
kubectl -n honeybeepf port-forward svc/honeybeepf-llm-prometheus-server 9090:80
```

`Forwarding from` と表示されたら、別のターミナルでクエリを実行します (`jq` を使います)。

```bash
curl -sS localhost:9090/api/v1/query --data-urlencode \
  'query=sum by (target_namespace) (increase(honeybeepf_llm_cost_usd_total[1h]))' \
  | jq -r '.data.result[] | "\(.metric.target_namespace)\t$\(.value[1])"'
```

各行は Namespace と、[価格表](cost.md)の定価で計算した USD の支出です。例:

```
team-b  $0.7763023104070405
team-a  $0.3274003639177544
team-c  $0.06609820396581687
```

何も出力されない場合は、価格のある呼び出しがまだ Prometheus に届いていません。1 分後にもう一度実行してください。価格のないモデルへの呼び出しは、代わりに `honeybeepf_llm_unpriced_tokens_total` に数えられます。

### 同梱の Prometheus がデータを保持する期間 { #how-long-the-bundled-prometheus-keeps-data }

同梱の Prometheus は、クラスターのデフォルト StorageClass の 8Gi ボリュームに、最大 7 GB までメトリクスを 35 日間保持します。そのため、1 か月分の支出は Prometheus が再起動しても残ります。1 分ごとのスクレイプでは 1 つの系列が 35 日間で約 100 KB を使うので、10,000 系列で約 1 GB が必要です。`target_pod_name` があるため、Pod の作成と削除に応じて系列の数が増えます。

デフォルト StorageClass がないクラスターでは、ボリュームが `Pending` のままになり、Prometheus は起動しません。クラスを指定するか、テスト用クラスターでは Pod が再起動するまでだけデータを保持してください。このコマンドは、初回のインストールでも、すでにインストール済みでボリュームが `Pending` のままの場合でも使えます。

```bash
helm upgrade --install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf \
  --set prometheus.server.persistentVolume.storageClass=<class>
# または、Pod の再起動でデータが失われる設定:
#   --set prometheus.server.persistentVolume.enabled=false
```

`spec is immutable` で失敗する場合、ボリュームは別のクラスで作成されています。`helm uninstall honeybeepf-llm-prometheus -n honeybeepf` を実行してそのボリュームと中のデータをすべて削除してから、もう一度コマンドを実行してください。

1 か月より長く保持するには、`prometheus.server.retention`、`prometheus.server.retentionSize`、`prometheus.server.persistentVolume.size` を一緒に増やすか、Prometheus の `remote_write` で長期保存先 (Thanos、Mimir、VictoriaMetrics) にメトリクスを送ってください。

### 同梱の Prometheus を Prometheus 3 にアップグレードする { #upgrading-the-bundled-prometheus-to-prometheus-3 }

0.6.0 より後のチャートは、Prometheus 2.48 の代わりに Prometheus 3 を同梱しています。`helm upgrade` ではボリュームとその上のデータが残り、アラートルールとダッシュボードはこれまでどおり動作します。先に次の点を確認してください。

- 0.6.0 のチャートに戻すと、データが失われることがあります。Prometheus 3 が書き込むデータブロックは Prometheus 2.55 以降でしか読めず、0.6.0 のチャートは 2.48 を実行します。ロールバックする可能性がある場合は、アップグレードの前にボリュームのスナップショットを取ってください。
- アップグレードをまたぐ時間範囲のレイテンシーのパーセンタイルは、正しくない値になることがあります。Prometheus 3 はヒストグラムのバケットラベル `le="1"` を `le="1.0"` として保存するためです。時間範囲がアップグレード時点を含まなくなれば、再び正しい値になります。
- 独自に作成したクエリとルール: Prometheus 3 では、正規表現の `.` が改行にも一致し、`[5m]` などの範囲はちょうど開始時点にあるサンプルを含まなくなり、`holt_winters` は今では `double_exponential_smoothing` になり、`--enable-feature=promql-experimental-functions` を指定した場合にのみ使用できます。[Prometheus 3 移行ガイド](https://prometheus.io/docs/prometheus/latest/migration/)を参照してください。
- 独自に追加したスクレイプジョブ: `prometheus.serverFiles."prometheus.yml".scrape_configs` の下のリストは、チャートのデフォルトのジョブを置き換えるのではなく、その後ろに追加されるようになりました。ジョブを `prometheus.scrapeConfigs` マップに移すか、`prometheus.scrapeConfigs: null` を設定して独自のリストだけを残してください。
- 独自に作成したリラベル設定: アノテーション付きの Service 向けのジョブと API サーバー向けのジョブは EndpointSlice を通じてターゲットを検出するようになったため、`__meta_kubernetes_endpoint_*` または `__meta_kubernetes_endpoints_*` ラベルを読むリラベル設定は、代わりに `__meta_kubernetes_endpointslice_*` ラベルを読む必要があります (例: `__meta_kubernetes_endpointslice_port_name`)。有効な `Content-Type` ヘッダーを付けずに応答するターゲットは、スクレイプに失敗するようになりました。

## クラスター外の Collector { #a-collector-outside-the-cluster }

クラスター外の Collector にメトリクスを送るには、TLS を使い、Collector が求める場合は認証ヘッダーも設定します。

```bash
kubectl -n honeybeepf create secret generic otel-ca --from-file=ca.crt=./collector-ca.crt   # only for a private CA
kubectl -n honeybeepf create secret generic otel-auth --from-literal=headers='authorization=Bearer <token>'
helm upgrade --install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values \
  --set output.otlp.endpoint=https://otel.example.com:4317 \
  --set output.otlp.caSecret=otel-ca \
  --set output.otlp.headersSecret.name=otel-auth --set output.otlp.headersSecret.key=headers
```

`--reset-then-reuse-values` (Helm 3.14 以降) は、以前に設定した値を残し、それ以外は今インストールするチャートから取るため、新しいチャートは自分のイメージを実行します。`--reuse-values` だと前のチャートのイメージダイジェストが残ります。

`https://` のエンドポイントは、`caSecret` が設定されていればその CA で、設定されていなければシステムのルート証明書で検証されます。`host:port` と `http://` は平文のままです。

## kube-prometheus-stack { #kube-prometheus-stack }

Prometheus Operator は ServiceMonitor が指す対象を収集し、PrometheusRule からルールを読み込みます。どちらも kube-prometheus-stack リリースの `release` ラベルで選ばれます。同梱の Prometheus は入れずに、この 2 つを有効にします (0.6.0 より後のチャート)。

```bash
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf \
  --set opentelemetry-collector.serviceMonitor.enabled=true \
  --set opentelemetry-collector.serviceMonitor.extraLabels.release=kube-prometheus-stack
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317 \
  --set alerts.prometheusRule.enabled=true \
  --set alerts.prometheusRule.labels.release=kube-prometheus-stack
```

ServiceMonitor は Collector の `prometheus` ポート 8889 を収集します。代わりに既に運用している Collector を使うには、`output.otlp.endpoint` をその Collector に向けます。exporter の `namespace` を設定しない限り、その `prometheus` exporter はエージェントのメトリクス名をそのまま保存します。

## 権限とリソース { #permissions-and-resources }

エージェントには `hostPID` と、`BPF`、`PERFMON`、`SYS_ADMIN`、`SYS_PTRACE`、`DAC_READ_SEARCH`、`NET_ADMIN`、`SYS_RESOURCE` の各ケーパビリティが必要です。リソース要求はノードごとに 50m CPU / 128Mi (制限は 1 CPU / 1Gi) です。[`values.yaml`](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/honeybeepf-llm/values.yaml) を参照してください。

このうち 2 つのケーパビリティは、古いカーネルでのみ必要です。チャートは 1 回のインストールでどのノードでも動くようにこれらを付与していますが、すべてのノードのカーネルが新しければ削除できます。

| ケーパビリティ | 必要になるノードのカーネル | 理由 | 削除できる条件 (すべてのノードのカーネル) |
|---|---|---|---|
| `NET_ADMIN` | 6.9 より前のカーネル | エージェントは平文キャプチャーが無効でも起動時にソケットマップを作成し、これらのカーネルではそのために `NET_ADMIN` が必要です | 6.9 以降 |
| `SYS_RESOURCE` | 5.11 より前のカーネル | これらのカーネルは BPF マップのメモリーを memlock の上限に含めて数えるため、エージェントは起動時にこの上限を引き上げます | 5.11 以降 |

このリストは設定すると丸ごと置き換わるため、ほかの 5 つは必ず含めてください。たとえば、すべてのノードで 6.9 以降が動いている場合は次のようにします。

```yaml
securityContext:
  capabilities:
    add: [BPF, PERFMON, SYS_ADMIN, SYS_PTRACE, DAC_READ_SEARCH]
```

ノードのカーネルが必要とするケーパビリティが欠けていると、エージェントは起動時のマップ作成中に `Operation not permitted` で終了します。`DAC_READ_SEARCH` がない場合は起動しますが、root 以外のユーザーで動き、TLS ライブラリのファイルが削除されているプログラムは記録されません。読み込んだあとにライブラリを削除する netty-tcnative を使う Java や、パッケージの更新でライブラリが置き換えられたあとも動き続けているプログラムが該当します。

## アップグレード { #upgrade }

上でインストールした 3 つのチャートをアップグレードする手順です。0.7.0 からのアップグレードで検証しました。0.6.0 以前からの場合は、[同梱の Prometheus を Prometheus 3 にアップグレードする](#upgrading-the-bundled-prometheus-to-prometheus-3)も読んでください。

0.7.0 からアップグレードする前に、次の点を確認してください。

- `opentelemetry-collector.config` の下に独自に設定した値は、`opentelemetry-collector.alternateConfig` に移す必要があります。移さないと、エラーなしで無視されます。[Collector の設定の変更 (英語)](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/README.md#changing-the-collectors-configuration)を参照してください。
- エージェントには新しいケーパビリティ `DAC_READ_SEARCH` が必要です ([用途](#permissions-and-resources))。許可するケーパビリティをリストで制限するポリシーがあればそこに追加し、`securityContext.capabilities.add` を独自に設定している場合はそのリストにも追加してください。
- Pod Security レベル `baseline` または `restricted` を強制している Namespace は、先に `privileged` に変更する必要があります。変更しないと、古いエージェントは削除され、新しいエージェントは起動できません。[上記](#agent-collector-and-prometheus)のラベル付けコマンドに `--overwrite` を付けて実行してください。

次に、Helm 3.14 以降でチャートをアップグレードします。インストールしていないチャートは省いてください。

```bash
helm upgrade honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values
```

`--reset-then-reuse-values` は、設定した値を残し、それ以外は新しいチャートから取ります。`--reuse-values` は使わないでください。古いチャートのイメージダイジェストが残り、古いエージェントが動き続けることになります。0.7.0 より後のエージェントのチャートは、このようなアップグレードを止め、正しいフラグを示すエラーを出します。

どのバージョンが動いているかを確認します。

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix --tail=-1 | grep 'honeybeepf-llm starting'
```

各エージェントの最初のログ行に `version=` があり、インストールしたバージョンと一致している必要があります。`helm list` ではわかりません。表示されるのはチャートのバージョンで、動いているエージェントのバージョンではないためです。

アップグレード中は一部の呼び出しが抜けます。1 台の k3s ノードで測定した結果です。

- ノードのエージェントが入れ替わる約 10 秒の間に行われた LLM 呼び出しは記録されません。イメージの取得が遅いと、この時間は長くなります。
- Collector の Pod が入れ替わるとき、約 1 分間の呼び出しとコストがダッシュボードから抜けます。カウンターは増え続けますが、`increase()` にはその増加分が見えません。

元に戻すには `helm rollback honeybeepf-llm -n honeybeepf` を実行し、前のバージョンに戻したいチャートがほかにもあれば、その名前でも同じように実行してください。

## アンインストール { #uninstall }

```bash
helm uninstall honeybeepf-llm honeybeepf-llm-otel-collector honeybeepf-llm-prometheus -n honeybeepf
kubectl delete namespace honeybeepf
```

リリースをインストールする前に、[署名を検証](verify.md)できます。手元でチェックアウトしたソースからビルドしたイメージを実行するには、[ソースからビルドする](build.md)を参照してください。
