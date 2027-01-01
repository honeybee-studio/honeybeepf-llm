<!-- translated from docs/en/faq.md, git blob a8f18dd83a6c -->

# よくある質問 { #faq }

!!! note ""
    このページは英語の原文を翻訳したものです。内容が異なる場合は[英語の原文](https://honeybee-studio.github.io/honeybeepf-llm/faq/)が正しい内容です。

## アプリを変更する必要はありますか? { #do-i-have-to-change-my-apps }

いいえ。アプリはこれまでどおり、自身の SDK とキーでプロバイダーを直接呼び出します。変更するベース URL も、インポートするライブラリも、再デプロイするものもありません。[仕組み](how-it-works.md)を参照してください。

## リクエスト経路に割り込んだり、呼び出しが遅くなったりしますか? { #does-it-sit-in-the-request-path-or-slow-my-calls-down }

いいえ。エージェントはノード上で TLS バッファーのコピーを読み取ります。リクエストはこれまでとまったく同じようにプロバイダーへ送られ、エージェントを待つ処理はありません。ただし TLS のプローブは TLS の読み書きのたびに呼び出し元のスレッドで動き、ノード上のファイルオープン、プロセスの開始と終了のたびにも小さなフックが動きます。どちらもそこに CPU と遅延をわずかに加えます。このコスト、エージェント自身が使う CPU とメモリー、および負荷時のスループットへの影響は、[オーバーヘッドのベンチマーク](benchmark.md)で測定しています。動作するカーネルは[ノードには何が必要ですか?](#what-does-it-need-on-the-nodes)にあります。

## プロンプトや API キーを読み取りますか? { #does-it-read-my-prompts-and-api-keys }

TLS を読み取るツールである以上、プローブは各呼び出しの復号されたバイト列を、ノード上のエージェントのメモリーにコピーします。エージェントはそれを解析して usage フィールドを取り出し、その後破棄します。プロンプト、レスポンス、API キー、ホスト名以外のヘッダーがエクスポートされたりログに記録されたりすることはありません。何がエクスポートされ、何がログに記録されるかは、[セキュリティレビュー](security-review.md#3-data-handling)にフィールド単位で記載しています。

## すべてのノードで平文を読むエージェントはリスクではありませんか? { #is-an-agent-that-reads-plaintext-on-every-node-a-risk }

ノードレベルの監視エージェントやセキュリティエージェントと同じく、信頼するかどうかの判断です。この権限があれば、エージェントはノード上のどのプロセスのメモリーも読めます。その権限で行うことは限られています。エクスポートするのはメトリクスだけで、本文、キー、ホスト名以外のヘッダーはログに記録せず、待ち受けポートも開きません。イメージとチャート (0.3.1 以降)、リリースバイナリー (0.4.0 以降) は keyless cosign で署名され、イメージには SBOM とビルドの来歴 (provenance) が付いているので、実行するものを自分で確認できます ([検証](verify.md))。[セキュリティレビュー](security-review.md)に、すべてのフック、権限、既知の制約をまとめています。

## 数値はどのくらい正確ですか? { #how-accurate-are-the-numbers }

トークン数はプロバイダー自身が報告した値です。エージェントは各レスポンスの usage フィールドを読み取り、キャッシュと推論のトークンも含めます。エージェントへの変更のたびに、記録したプロバイダーのレスポンスで検査しています ([精度チェック](accuracy.md))。コストは推定値で、これらのトークン数に日付付きの価格表を掛けたものです。価格表には契約価格を重ねられます ([コストと価格](cost.md))。独自の価格を入れない場合はクレジットや割引を差し引く前の定価なので、請求額とは一致しません。何と比べるべきかは[請求額との比較](cost.md#comparing-with-your-bill)にあり、実際の請求データとの照合はまだ済んでいません ([#94](https://github.com/honeybee-studio/honeybeepf-llm/issues/94))。エージェントが捉えたのに読み取れなかった呼び出しも、黙って破棄されることはなく、理由とともに計上されます。

## どのプロバイダー、言語、プロトコルに対応していますか? { #which-providers-languages-and-protocols-does-it-cover }

OpenAI、Anthropic、Gemini、Bedrock、Azure OpenAI、Vertex AI、Meta と、多くの OpenAI 互換 API に対応しています。Python、Node.js、Go、curl など OpenSSL または GnuTLS を使うあらゆるプログラムからの呼び出しを、HTTP/1.1 と HTTP/2 (ストリーミングを含む) で、また OpenAI Realtime、Responses、Gemini Live は WebSocket で扱います。Java、NSS、Go 1.20 未満、その他の WebSocket API、HTTP/3 にはまだ対応していません。rustls と、プログラムに組み込まれた BoringSSL や aws-lc (Claude Code、Codex) は、実験的な[組み込み TLS のプローブ](guides/built-in-tls.md)を使う場合のみ対応します。対応表の全体は[サポート対象](providers.md)にあり、クラスター内で観測できていないワークロードは[メトリクス](guides/coverage.md)で一覧できます。

## 何が見えないのですか? { #what-does-it-not-see }

エージェントのいるノードで動いていないものは、すべて見えません。同じキーを使ってノート PC、クラスター外の CI ランナー、別のクラスターから行った呼び出しや、ベンダーのサーバー上で動くホスト型のコーディングエージェントがそうです。Claude Managed Agents のセッションは、モデルの呼び出しを Anthropic 側で実行します。エージェントは、セッションの累計値が増えた分を、それがノード上の Pod に届いたとき、つまりセッション作成のレスポンスとセッションのイベントストリームでだけ記録します ([Managed Agents のセッション](metrics.md#managed-agents-sessions))。ノード内でも、まだプローブしていない TLS スタックを使うプログラムは見えません (上の回答を参照)。そうしたワークロードの候補は[メトリクス](guides/coverage.md)で確認できます。

## すでに LiteLLM などの LLM ゲートウェイを運用しています。これは必要ですか? { #we-already-run-an-llm-gateway-such-as-litellm-do-we-need-this }

呼び出し経路の中で行うことには、ゲートウェイのほうが適しています。予算を超えた呼び出しの拒否、ルーティングとフェイルオーバー、キャッシュ、そしてプロバイダーのキーを預かってアプリにキーを持たせないことです。エージェントは呼び出し経路の外で記録するだけなので、呼び出しを止めることはできません。その代わり、SDK からの直接の呼び出しや、実験的な[組み込み TLS のプローブ](guides/built-in-tls.md)を使う場合の Claude Code などのコーディングエージェントのように、ゲートウェイを迂回する呼び出しも捉え、アプリを変更せずに各呼び出しに呼び出し元の Pod を付けます。両者は併用できます。クラスター内のゲートウェイを `gateway: true` 付きで (アプリが平文の HTTP で呼ぶ場合は `plaintext` も) [プロバイダー](guides/custom-providers.md)として登録すると、アプリからゲートウェイへの呼び出しはアプリの Pod の下に `hop="gateway"` 付きで記録され、ダッシュボードの合計からは除かれるので、1 回の呼び出しは 1 回だけ数えられます ([ゲートウェイを経由する呼び出し](cost.md#calls-through-a-gateway))。

## プロバイダーの使用量ダッシュボードではだめなのですか? { #why-not-use-the-providers-usage-dashboards }

プロバイダーのダッシュボードは、支出をプロジェクト、ワークスペース、API キー、ユーザーの単位で分けます。呼び出した ID の単位であって、ワークロードの単位ではありません。そこでワークロードごとに分けるには、ワークロードごとにキーやプロジェクトを用意するか、すべての呼び出しにタグを付ける必要があります。複数のサービスが 1 つのキーを共有していたり、CI のエージェントが 1 つのサービスアカウントで動いていたりすると、どの Namespace や Pod が使ったのかはわかりません。エージェントは各呼び出しに Namespace、Pod、所有するワークロードを付けます。照合すべき請求は、引き続きプロバイダー自身のデータです。

## 支出の暴走を止められますか? { #can-it-stop-runaway-spend }

エージェント単体では止められません。呼び出し経路にいないため、呼び出しを記録はしても拒否はできません。チャートには、自分で設定する Namespace ごとの 1 日あたりの USD 予算に対する Prometheus のアラートルールが含まれています。`LLMSpendPaceOverBudget` は直近 1 時間のペースだと 1 日以内に予算を超えるときに、`LLMSpendOverBudget` は直近 24 時間で予算を超えたときに、`LLMSpendSpike` は 1 時間のコストが昨日の同じ時間帯の数倍になると発火します ([アラート](alerts.md))。これらを Alertmanager に送り、呼び出しを拒否するにはプロバイダーの支出上限かゲートウェイを使ってください。

## トークン数でチームを順位付けしてよいですか? { #should-we-use-token-counts-to-rank-teams }

おすすめしません。エージェントはコスト配分のために作られています。どの Namespace、ワークロード、モデルが使っているかを示し、ショーバック、予算、そしてプロンプトキャッシュの取りこぼしのような無駄の発見に使うものです。呼び出しに付けるのは人ではなく Pod とワークロードで、トークン量は仕事の価値をほとんど表しません。トークン数で順位を付ければ、より多く使うことが評価されてしまいます。

## ノードには何が必要ですか? { #what-does-it-need-on-the-nodes }

x86-64 または arm64 で、BTF が有効な Linux 5.10 以降、または RHEL 8.10、9.6、9.7 のカーネルが必要です。エージェントは特権コンテナではありませんが、ノード全体に及ぶ権限を持ちます。ホストの PID 名前空間を共有し (`hostPID`)、`BPF`、`PERFMON`、`SYS_ADMIN`、`SYS_PTRACE`、`DAC_READ_SEARCH` (古いカーネルでは `NET_ADMIN` と `SYS_RESOURCE` も) を追加するため、ノード上のどのプロセスのメモリも、どのファイルも読めます。詳細は[インストール](install.md#permissions-and-resources)と[セキュリティレビュー](security-review.md#2-privileges)で説明しています。Linux ノードでのみ動作し、EKS Fargate や GKE Autopilot のように、これらの設定を持つ DaemonSet を拒否する環境では動きません。

## Kubernetes なしでも動きますか? { #does-it-work-without-kubernetes }

はい。`k8s` フィーチャーなしでビルドしたバイナリーとして、Linux ホスト上で動きます。その場合、メトリクスには Namespace、Pod、ワークロードのラベルが付きません。[Kubernetes なしで実行する](run-binary.md)を参照してください。

## バグの報告やプロバイダーの追加の依頼はどこでできますか? { #where-do-i-report-a-bug-or-ask-for-a-provider }

[GitHub Issues](https://github.com/honeybee-studio/honeybeepf-llm/issues) で受け付けています。
