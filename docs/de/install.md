<!-- translated from docs/en/install.md, git blob d5c2cdf15cce -->

# Installation { #install }

!!! note ""
    Diese Seite ist eine Übersetzung des englischen Originals. Bei Abweichungen gilt das [englische Original](https://honeybee-studio.github.io/honeybeepf-llm/install/).

Der [Schnellstart](quickstart.md) installiert nur den Agenten und liest die Aufrufe aus seinem Log. Diese Seite installiert ihn zusammen mit der Metrik-Pipeline: Der Agent sendet OpenTelemetry-Metriken an einen Collector, den Prometheus ausliest, und die [Grafana-Dashboards](grafana/README.md) lesen aus Prometheus.

## Agent, Collector und Prometheus { #agent-collector-and-prometheus }

Erfordert einen Kubernetes-Cluster, auf dessen Nodes ein Linux-Kernel 5.10+ oder ein RHEL-Kernel 8.10 / 9.6 / 9.7 läuft, sowie `kubectl` und Helm 3. Diese Schritte installieren das neueste Release, v0.7.0, mit einem mitgelieferten Prometheus und OpenTelemetry Collector. Jedes Release veröffentlicht die drei Charts unter seiner eigenen Version in `oci://ghcr.io/honeybee-studio/charts`; geben Sie daher bei allen dieselbe `--version` an.

GKE Autopilot und EKS Fargate werden nicht unterstützt: Autopilot blockiert den Host-Zugriff, den der Agent braucht, und Fargate führt keine DaemonSets aus. Wenn Ihr Cluster Pod Security erzwingt, braucht der Namespace des Agenten die Stufe `privileged`. Versehen Sie ihn nach dem Anlegen mit dem Label: `kubectl label namespace honeybeepf pod-security.kubernetes.io/enforce=privileged`.

```bash
kubectl create namespace honeybeepf
helm install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317
```

LLM-Aufrufe live verfolgen:

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

Der Befehl verfolgt den Agenten auf jedem Node, bei bis zu 50 Nodes (erhöhen Sie `--max-log-requests` für mehr). Der [Schnellstart](quickstart.md#2-watch-the-calls) erklärt, was jede Art von Zeile bedeutet.

```
[pod/honeybeepf-llm-9xpjt/honeybeepf-llm] 2026-12-31T09:09:35.286973Z  INFO honeybeepf_llm::probes::builtin::llm::processor::background: LLM SUCCESS | PID: 23326 | Model: claude-sonnet-4-5 | Transport: tls | Latency: 0.01s | Tokens: 1900 (Prompt: 1500, Compl: 400, Cache read: 0, Cache write: 0) | Pod: team-b/support-bot-5cc7dbd5d8-gl8nx | List cost: $0.0105
```

Das mitgelieferte Prometheus ist der Service `honeybeepf-llm-prometheus-server` (Port 80) im Namespace `honeybeepf`; die [Metrik-Referenz](metrics.md) enthält Beispielabfragen, und [Grafana-Dashboards](grafana/README.md) zeigt, wie das Kosten-Dashboard geladen wird.

Es lädt die [Alert-Regeln](alerts.md) aus der ConfigMap `honeybeepf-llm-alert-rules` des Agent-Charts, sodass Budgets und die übrigen `alerts.*`-Werte, die am Agent-Chart gesetzt sind, dort ankommen, aber nur, solange beide Charts im selben Namespace liegen (Charts nach 0.6.0).

### Kosten pro Namespace ansehen { #see-the-cost-per-namespace }

Etwa 3 Minuten nach den ersten Aufrufen (jede neue Zeitreihe [beginnt 90 Sekunden lang bei 0](metrics.md#a-new-series-starts-at-0), der Agent exportiert alle 30 Sekunden, Prometheus fragt jede Minute ab) liefert das mitgelieferte Prometheus die geschätzten USD pro aufrufendem Namespace in der letzten Stunde. Leiten Sie seinen Port weiter und lassen Sie diesen Befehl laufen:

```bash
kubectl -n honeybeepf port-forward svc/honeybeepf-llm-prometheus-server 9090:80
```

Sobald er `Forwarding from` ausgibt, führen Sie die Abfrage in einem zweiten Terminal aus (sie verwendet `jq`):

```bash
curl -sS localhost:9090/api/v1/query --data-urlencode \
  'query=sum by (target_namespace) (increase(honeybeepf_llm_cost_usd_total[1h]))' \
  | jq -r '.data.result[] | "\(.metric.target_namespace)\t$\(.value[1])"'
```

Jede Zeile ist ein Namespace und seine Ausgaben in USD zu den Listenpreisen der [Preistabelle](cost.md), zum Beispiel:

```
team-b  $0.7763023104070405
team-a  $0.3274003639177544
team-c  $0.06609820396581687
```

Keine Ausgabe bedeutet, dass noch kein Aufruf mit Preis bei Prometheus angekommen ist; versuchen Sie es in einer Minute erneut. Aufrufe von Modellen ohne Preis werden stattdessen in `honeybeepf_llm_unpriced_tokens_total` gezählt.

### Wie lange das mitgelieferte Prometheus Daten aufbewahrt { #how-long-the-bundled-prometheus-keeps-data }

Das mitgelieferte Prometheus bewahrt Metriken 35 Tage lang auf, höchstens 7 GB, auf einem 8Gi-Volume der Standard-StorageClass des Clusters, sodass ein Kalendermonat an Ausgaben einen Neustart von Prometheus übersteht. Bei der Abfrage im Minutentakt belegt eine Zeitreihe über 35 Tage etwa 100 KB, 10.000 Zeitreihen brauchen also etwa 1 GB; `target_pod_name` lässt die Zahl wachsen, wenn Pods kommen und gehen.

In einem Cluster ohne Standard-StorageClass bleibt das Volume `Pending`, und Prometheus startet nicht. Geben Sie eine Klasse an oder behalten Sie die Daten in einem Testcluster nur bis zum Neustart des Pods. Der Befehl funktioniert bei einer Erstinstallation und auch dann, wenn das Volume einer bestehenden Installation bereits `Pending` ist:

```bash
helm upgrade --install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf \
  --set prometheus.server.persistentVolume.storageClass=<class>
# oder, Daten gehen beim Neustart des Pods verloren:
#   --set prometheus.server.persistentVolume.enabled=false
```

Schlägt er mit `spec is immutable` fehl, wurde das Volume mit einer anderen Klasse angelegt. Führen Sie `helm uninstall honeybeepf-llm-prometheus -n honeybeepf` aus, was dieses Volume und alle Daten darauf löscht, und danach den Befehl erneut.

Um mehr als einen Monat aufzubewahren, erhöhen Sie `prometheus.server.retention`, `prometheus.server.retentionSize` und `prometheus.server.persistentVolume.size` gemeinsam, oder senden Sie die Metriken mit Prometheus `remote_write` an einen Langzeitspeicher (Thanos, Mimir, VictoriaMetrics).

### Das mitgelieferte Prometheus auf Prometheus 3 aktualisieren { #upgrading-the-bundled-prometheus-to-prometheus-3 }

Charts nach 0.6.0 liefern Prometheus 3 statt Prometheus 2.48 mit. `helm upgrade` behält das Volume und die Daten darauf, und die Alert-Regeln und Dashboards funktionieren wie bisher. Prüfen Sie vorher Folgendes:

- Die Rückkehr zum Chart 0.6.0 kann zu Datenverlust führen: Prometheus 3 schreibt Datenblöcke, die nur Prometheus 2.55 oder neuer lesen kann, und im Chart 0.6.0 läuft 2.48. Erstellen Sie vor dem Upgrade einen Snapshot des Volumes, falls ein Rollback infrage kommt.
- Latenz-Perzentile über ein Zeitfenster, das das Upgrade umfasst, können falsch sein, weil Prometheus 3 das Histogramm-Bucket-Label `le="1"` als `le="1.0"` speichert; sie stimmen wieder, sobald das Fenster das Upgrade nicht mehr abdeckt.
- Eigene Abfragen und Regeln: In Prometheus 3 passt `.` in einem regulären Ausdruck auch auf einen Zeilenumbruch, ein Bereich wie `[5m]` enthält ein Sample genau an seinem Anfang nicht mehr, und `holt_winters` heißt jetzt `double_exponential_smoothing` und ist nur mit `--enable-feature=promql-experimental-functions` verfügbar. Siehe den [Prometheus-3-Migrationsleitfaden](https://prometheus.io/docs/prometheus/latest/migration/).
- Eigene Scrape-Jobs: Eine Liste unter `prometheus.serverFiles."prometheus.yml".scrape_configs` wird jetzt nach den Standard-Jobs des Charts angehängt, statt sie zu ersetzen. Verschieben Sie Ihre Jobs in die Map `prometheus.scrapeConfigs`, oder setzen Sie `prometheus.scrapeConfigs: null`, um nur Ihre Liste zu behalten.
- Eigene Relabelings: Die Jobs für annotierte Services und für den API-Server finden Ziele jetzt über EndpointSlices, sodass ein Relabeling, das `__meta_kubernetes_endpoint_*`- oder `__meta_kubernetes_endpoints_*`-Labels liest, stattdessen die `__meta_kubernetes_endpointslice_*`-Labels lesen muss (zum Beispiel `__meta_kubernetes_endpointslice_port_name`). Das Scrapen eines Ziels, das ohne gültigen `Content-Type`-Header antwortet, schlägt jetzt fehl.

## Ein Collector außerhalb des Clusters { #a-collector-outside-the-cluster }

Um Metriken an einen Collector außerhalb des Clusters zu senden, verwenden Sie TLS und, falls der Collector es verlangt, einen Auth-Header:

```bash
kubectl -n honeybeepf create secret generic otel-ca --from-file=ca.crt=./collector-ca.crt   # only for a private CA
kubectl -n honeybeepf create secret generic otel-auth --from-literal=headers='authorization=Bearer <token>'
helm upgrade --install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values \
  --set output.otlp.endpoint=https://otel.example.com:4317 \
  --set output.otlp.caSecret=otel-ca \
  --set output.otlp.headersSecret.name=otel-auth --set output.otlp.headersSecret.key=headers
```

`--reset-then-reuse-values` (Helm 3.14 oder neuer) behält die zuvor gesetzten Werte und nimmt alles andere aus dem Chart, das Sie jetzt installieren, sodass ein neueres Chart sein eigenes Image ausführt; `--reuse-values` würde den Image-Digest des vorherigen Charts behalten.

Ein `https://`-Endpunkt wird gegen die CA aus `caSecret` geprüft, sofern gesetzt, andernfalls gegen die Root-Zertifikate des Systems; `host:port` und `http://` bleiben unverschlüsselt.

## kube-prometheus-stack { #kube-prometheus-stack }

Der Prometheus Operator fragt ab, was ein ServiceMonitor benennt, und lädt Regeln aus einer PrometheusRule; beide werden über das Label `release` Ihres kube-prometheus-stack-Releases ausgewählt. Lassen Sie das mitgelieferte Prometheus weg und schalten Sie beide ein (Charts nach 0.6.0):

```bash
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf \
  --set opentelemetry-collector.serviceMonitor.enabled=true \
  --set opentelemetry-collector.serviceMonitor.extraLabels.release=kube-prometheus-stack
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317 \
  --set alerts.prometheusRule.enabled=true \
  --set alerts.prometheusRule.labels.release=kube-prometheus-stack
```

Der ServiceMonitor fragt den `prometheus`-Port des Collectors ab, 8889. Um stattdessen einen Collector zu verwenden, den Sie bereits betreiben, richten Sie `output.otlp.endpoint` auf ihn: Sein `prometheus`-Exporter speichert die Metriknamen des Agenten unverändert, solange der `namespace` des Exporters nicht gesetzt ist.

## Berechtigungen und Ressourcen { #permissions-and-resources }

Der Agent benötigt `hostPID` sowie die Capabilities `BPF`, `PERFMON`, `SYS_ADMIN`, `SYS_PTRACE`, `DAC_READ_SEARCH`, `NET_ADMIN` und `SYS_RESOURCE` und fordert pro Node 50m CPU / 128Mi an (Limits 1 CPU / 1Gi); siehe [`values.yaml`](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/honeybeepf-llm/values.yaml).

Zwei dieser Capabilities werden nur auf älteren Kerneln benötigt. Das Chart vergibt sie, damit eine einzige Installation auf jedem Node funktioniert; wenn alle Ihre Nodes mit einem neueren Kernel laufen, können Sie sie entfernen:

| Capability | Benötigt auf einem Node mit | Grund | Entfernbar, wenn jeder Node diesen Kernel hat |
|---|---|---|---|
| `NET_ADMIN` | einem Kernel vor 6.9 | der Agent erstellt beim Start eine Socket-Map, auch wenn die Klartext-Erfassung aus ist, und diese Kernel verlangen dafür `NET_ADMIN` | 6.9 oder neuer |
| `SYS_RESOURCE` | einem Kernel vor 5.11 | diese Kernel rechnen den Speicher von BPF-Maps auf das memlock-Limit an, das der Agent beim Start anhebt | 5.11 oder neuer |

Wer die Liste setzt, ersetzt sie vollständig. Behalten Sie daher die anderen fünf bei, zum Beispiel auf Nodes, die alle mit 6.9 oder neuer laufen:

```yaml
securityContext:
  capabilities:
    add: [BPF, PERFMON, SYS_ADMIN, SYS_PTRACE, DAC_READ_SEARCH]
```

Fehlt eine Capability, die der Kernel des Nodes benötigt, bricht der Agent beim Start mit `Operation not permitted` ab, sobald er eine Map anlegt. Ohne `DAC_READ_SEARCH` startet er, erfasst aber kein Programm, das als Nicht-root-Benutzer läuft und dessen TLS-Bibliotheksdatei gelöscht wurde: Java mit netty-tcnative, das die Bibliothek nach dem Laden löscht, oder ein Programm, das noch läuft, nachdem ein Paket-Upgrade seine Bibliothek ersetzt hat.

## Upgrade { #upgrade }

Diese Schritte aktualisieren die drei oben installierten Charts. Sie wurden ab 0.7.0 getestet; ab 0.6.0 oder älter lesen Sie auch [Das mitgelieferte Prometheus auf Prometheus 3 aktualisieren](#upgrading-the-bundled-prometheus-to-prometheus-3).

Prüfen Sie vor dem Upgrade von 0.7.0 Folgendes:

- Eigene Werte unter `opentelemetry-collector.config` müssen nach `opentelemetry-collector.alternateConfig` umziehen, sonst werden sie ohne Fehlermeldung ignoriert. Siehe [Die Konfiguration des Collectors ändern (englisch)](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/README.md#changing-the-collectors-configuration).
- Der Agent benötigt eine neue Capability, `DAC_READ_SEARCH` ([wofür sie da ist](#permissions-and-resources)). Ergänzen Sie sie in einer Richtlinie, die Capabilities über eine Positivliste erlaubt, und in Ihrem eigenen `securityContext.capabilities.add`, falls Sie diese Liste gesetzt haben.
- Ein Namespace, der die Pod-Security-Stufe `baseline` oder `restricted` erzwingt, braucht zuerst `privileged`, sonst wird der alte Agent entfernt und der neue kann nicht starten. Führen Sie den Label-Befehl von [oben](#agent-collector-and-prometheus) mit `--overwrite` aus.

Aktualisieren Sie dann die Charts mit Helm 3.14 oder neuer. Lassen Sie Charts weg, die Sie nicht installiert haben:

```bash
helm upgrade honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values
```

`--reset-then-reuse-values` behält die von Ihnen gesetzten Werte und nimmt den Rest aus dem neuen Chart. Verwenden Sie nicht `--reuse-values`: Es behält den Image-Digest des alten Charts, wodurch der alte Agent weiterlaufen würde. Agent-Charts nach 0.7.0 brechen ein solches Upgrade mit einer Fehlermeldung ab, die das richtige Flag nennt.

Prüfen Sie, welche Version läuft:

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix --tail=-1 | grep 'honeybeepf-llm starting'
```

Die erste Logzeile jedes Agenten enthält `version=`; dort muss die Version stehen, die Sie installiert haben. `helm list` verrät das nicht: Es zeigt die Version des Charts, nicht die des laufenden Agenten.

Bei einem Upgrade fehlen einige Aufrufe. Gemessen auf einem einzelnen k3s-Node:

- LLM-Aufrufe, die während des Austauschs des Agenten auf einem Node stattfinden, etwa 10 Sekunden lang, werden nicht erfasst. Ein langsamer Image-Download verlängert diese Zeit.
- Wenn der Collector-Pod ausgetauscht wird, fehlt in den Dashboards etwa eine Minute an Aufrufen und Kosten: Die Zähler laufen weiter, aber `increase()` sieht diesen Anstieg nicht.

Um zurückzugehen, führen Sie `helm rollback honeybeepf-llm -n honeybeepf` aus, und dasselbe mit dem Namen jedes weiteren Charts, das Sie auf seine vorherige Version zurücksetzen möchten.

## Deinstallation { #uninstall }

```bash
helm uninstall honeybeepf-llm honeybeepf-llm-otel-collector honeybeepf-llm-prometheus -n honeybeepf
kubectl delete namespace honeybeepf
```

Vor der Installation eines Releases können Sie [seine Signaturen prüfen](verify.md). Wie Sie ein aus Ihrem eigenen Checkout gebautes Image ausführen, beschreibt [Aus dem Quellcode bauen](build.md).
