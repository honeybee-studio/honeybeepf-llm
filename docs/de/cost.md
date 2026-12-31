<!-- translated from docs/en/cost.md, git blob 68eb8acec654 -->

# Kosten und Preise { #cost-and-prices }

!!! note ""
    Diese Seite ist eine Übersetzung des englischen Originals. Bei Abweichungen gilt das [englische Original](https://honeybee-studio.github.io/honeybeepf-llm/cost/).

Für jeden erfassten Aufruf werden die Kosten in USD geschätzt: seine Token-Zahlen mal die Preise des Modells.

## Woher die Preise kommen { #where-prices-come-from }

- Eine datierte **eingebaute Preistabelle**, zugeordnet über den Modellnamen in der Antwort. Ein datierter Name wie `claude-sonnet-4-5@20250929` wird seinem Modell zugeordnet. Ein feinabgestimmtes OpenAI-Modell wie `ft:gpt-4.1-mini-2025-04-14:acme::id` erhält die Fine-Tuning-Preise seines Basis-Snapshots.
- **[Eigene Preise](guides/prices.md)** darübergelegt: Modelle, die in der Tabelle fehlen, oder ein vertraglicher Rabatt.
- Ein Modell ohne Preis wird **nie als $0 erfasst**: Seine Token landen stattdessen in `honeybeepf_llm_unpriced_tokens_total`.

**Wie ein Preis gewählt wird**

| | |
|---|---|
| Nach | dem Modellnamen, nicht dem Host: Azure OpenAI, Bedrock, Vertex AI und regionale Endpunkte werden wie die eigene API des Anbieters bepreist, daher wird ein regionaler Aufschlag wie bei OpenAI Data Residency (+10 %) nicht aufgeschlagen |
| Preise | die veröffentlichten Listenpreise der Anbieter; jeder Anbietereintrag nennt seine Preisseite und das Datum der Prüfung |
| Nicht enthalten | Tool-Gebühren pro Anfrage, etwa für die Websuche |

Bevor Sie einer Summe vertrauen, vergleichen Sie die Kosten mit `honeybeepf_llm_unpriced_tokens_total`.

!!! note
    Kostenmetriken erscheinen nur, wenn eine Preistabelle geladen wurde. Eine abgelehnte eingebaute Tabelle erzeugt nur eine Warnung im Log, und der Agent läuft dann ohne sie.

## Vergleich mit Ihrer Rechnung { #comparing-with-your-bill }

Die Kosten sind Listenpreis mal Token, vor allem, was Ihr Konto abzieht: Guthaben, Rabatte für zugesagte Nutzung oder Volumen und kostenlose Kontingente. Vergleichen Sie sie mit dem Rechnungsbetrag vor Guthaben und Rabatten, oder tragen Sie Ihre Vertragspreise als [eigene Preise](guides/prices.md) ein. Aufrufe, die der Agent nicht sieht, etwa von außerhalb des Clusters mit demselben Schlüssel, stehen auf der Rechnung, aber nicht in den Metriken.

Ab dem 12.01.2027 berechnen Gemini-4-Modelle Cache-Schreibvorgänge mit dem 1,25-Fachen des Input-Preises. Ihre Antworten nennen die aus dem Cache gelesenen Token, aber nicht die in den Cache geschriebenen, daher wird jedes geschriebene Token zum einfachen Input-Preis statt zum 1,25-Fachen gezählt, und die Metriken liegen unter der Rechnung. Eine Anfrage, die Cache-Schreibvorgänge abschaltet, zahlt den einfachen Input-Preis; dann stimmen beide überein.

Ausgaben pro Namespace über einen Abrechnungszeitraum, zum Vergleich mit der Rechnung (wählen Sie im Kosten-Dashboard für die Zeitraum-Panels Grafanas Bereich "This month"):

```promql
sum by (target_namespace) (increase(honeybeepf_llm_cost_usd_total[30d]))
```

Das umfasst nur die Daten, die Prometheus noch aufbewahrt: 35 Tage bei der mitgelieferten Installation, siehe [wie lange es Daten aufbewahrt](install.md#how-long-the-bundled-prometheus-keeps-data).

## Ausgaben pro Workload { #spend-per-workload }

```promql
sum by (target_namespace, target_workload_name) (rate(honeybeepf_llm_cost_usd_total[5m])) * 60
```

USD pro Minute, nach Namespace und Workload.

## Aufrufe über ein Gateway { #calls-through-a-gateway }

Ein Aufruf, der über ein Gateway im Cluster läuft (LiteLLM, ein Firmen-Proxy), wird zweimal ausgeführt: von der App zum Gateway und vom Gateway zum Anbieter. Wenn der Agent beide erfasst, tragen Sie das Gateway als [Anbieter](guides/custom-providers.md) mit `gateway: true` ein, damit sich die beiden Datensätze unterscheiden lassen:

| Datensatz | Labels | Verwendung |
|---|---|---|
| App → Gateway | der Pod der App, `hop="gateway"` | Ausgaben pro Team oder Workload |
| Gateway → Anbieter | der Pod des Gateways, kein `hop` | Gesamtausgaben: Modell und Nutzung laut Anbieter |

Die Zeitreihen eines Workloads enthalten nur dessen eigene Aufrufe. Für Ausgaben pro Namespace oder Workload ist daher kein Filter nötig, und das Gateway erscheint als ein weiterer Workload. Eine Summe über alle Workloads ohne den Gateway-Hop zählt jeden Aufruf genau einmal:

```promql
sum(increase(honeybeepf_llm_cost_usd_total{hop!="gateway"}[1d]))
```

Das mitgelieferte Kosten-Dashboard wendet das in seinen Gesamtsummen und in seinen Panels pro Modell, pro Modalität und pro Operation an.

!!! warning
    Setzen Sie `gateway: true` nur für ein Gateway, dessen Aufrufe an die Anbieter dieser Agent erfasst: eines, das auf den Nodes des Clusters läuft und die Anbieter über TLS oder einen `plaintext`-Eintrag aufruft. Bei einem Gateway außerhalb des Clusters ist sein Datensatz der einzige, und der obige Filter würde ihn verwerfen.

## Die Kostenmetriken { #the-cost-metrics }

| Metrik | Was sie zählt | Zusätzliche Labels |
|---|---|---|
| `honeybeepf_llm_cost_usd_total` | die Kosten jedes Aufrufs in USD | `cost_type`, `price_table_version` |
| `honeybeepf_llm_cache_savings_ceiling_usd_total` | wie viel Prompt-Caching höchstens hätte einsparen können | `cache_price`, `price_table_version` |
| `honeybeepf_llm_unpriced_tokens_total` | Token von Aufrufen, die nicht bepreist werden konnten | `reason`, `price_table_version` |

Alle drei tragen die Labels pro Aufruf (`model`, `status`, `attempt`, `target_namespace`, `target_pod_name`, `target_workload_kind`, `target_workload_name`), aber nicht `transport` oder `operation`. Die USD-Zähler haben keine Einheit, daher hängt der Exporter keine an den Namen an.

Eine neue Zeitreihe beginnt bei 0, damit `increase()` auch ihren ersten Aufruf zählt. Die Kosten dieses Aufrufs erscheinen etwa 3 Minuten später; siehe [Eine neue Zeitreihe beginnt bei 0](metrics.md#a-new-series-starts-at-0).

### `cost_type`: wie die Kosten aufgeteilt werden { #cost_type-how-the-cost-is-split }

Wie auf der Rechnung eines Anbieters. Anteile mit dem Wert null werden nicht addiert, ein Aufruf hat also nur die Zeitreihen, die er tatsächlich genutzt hat.

| `cost_type` | Abgerechnet für |
|---|---|
| `input` | Prompt-Token, die weder aus dem Cache gelesen noch in ihn geschrieben wurden |
| `cache_read` | Prompt-Token, die aus dem Cache des Anbieters bedient wurden |
| `cache_write` | Prompt-Token, die in den Cache des Anbieters geschrieben wurden; bei einem Modell ohne Preis für Cache-Schreibvorgänge zählen sie zu `input` |
| `output` | alle Completion-Token, einschließlich Reasoning-Token |
| `agent_session` | um wie viel die Listenkosten einer [Managed-Agents-Sitzung](metrics.md#managed-agents-sessions) gewachsen sind: ihre Modell-Token, Laufzeit und Server-Tools zu den Listenpreisen von Anthropic, wie die Sitzung sie meldet. Diese Zeilen haben kein `price_table_version` |

### `attempt`: bedient oder abgelehnt { #attempt-served-or-declined }

| `attempt` | Der Aufruf |
|---|---|
| `served` | der Anbieter hat ihn bedient |
| `declined` | ein früherer serverseitiger Fallback-Versuch, den der Anbieter zwar abgerechnet, dann aber umgeleitet hat: nur Token und Kosten, keine Anfragezahl und keine Latenz |
| `advisor` | ein Aufruf des Anthropic-Advisor-Tools innerhalb des bedienten Aufrufs, unter dem Advisor-Modell und zu dessen Preisen abgerechnet: nur Token und Kosten, keine Anfragezahl und keine Latenz |
| `compaction` | eine Zusammenfassung der Unterhaltung, die Claude auf dem Server geschrieben hat (Compaction), unter dem Modell des bedienten Aufrufs und zu dessen Preisen abgerechnet: nur Token und Kosten, keine Anfragezahl und keine Latenz. Eine Anfrage, die nur die Zusammenfassung verlangt, zählt als ein `served`-Aufruf mit 0 Token |
| `interrupted` | eine gestreamte Antwort, die vor ihrer endgültigen Usage abbrach, etwa eine abgebrochene Anfrage: nur die Token, die der Anbieter bis dahin gemeldet hatte, und deren Kosten, keine Anfragezahl und keine Latenz; der Aufruf selbst zählt als [nicht erfasst](metrics.md#calls-seen-but-not-recorded) |

Eine `interrupted`-Zeile enthält nur Zahlen, die der Anbieter vor dem Abbruch gesendet hat. Claude sendet Eingabe- und Cache-Token zuerst und die endgültige Ausgabezahl zuletzt, daher fehlt der größte Teil der Ausgabe einer abgebrochenen Antwort (das erste Ereignis enthält nur einen kleinen Startwert). Gemini sendet Zahlen mit seinen Chunks. OpenAI sendet die Usage nur am Ende, ein solcher Aufruf hat also keine Zeile. Anthropic [berechnet](https://support.claude.com/en/articles/8977456-how-do-i-pay-for-my-claude-api-usage) eine Anfrage, die auf dem Weg zum Erfolg war, als ihr Client die Verbindung trennte, und Google [kann](https://aistudio.google.com/docs/billing) einen nach dem ersten Chunk abgebrochenen Stream berechnen; deshalb gehören diese Zeilen zu den Summen. Keine der beiden Seiten sagt, dass der erfasste Betrag der berechnete ist. Über HTTP/2 kann auch ein abgeschlossener Aufruf als `interrupted` erscheinen, wenn das Ende seiner Antwort bei der Erfassung verloren ging. `{attempt!="interrupted"}` lässt diese Zeilen weg, nicht aber die `declined`-, `advisor`- und `compaction`-Zeilen, die dieselben Aufrufe haben können.

Für Aufrufe, die als Fehler erfasst werden, werden keine Kosten verbucht.

### `price_table_version` { #price_table_version }

Die `version` der eingebauten Tabelle, mit angehängtem `+custom-<hash>`, wenn Ihre Preise darübergelegt werden. Eine Preisänderung erscheint als neue Zeitreihe.

### Obergrenze der Cache-Einsparung { #cache-savings-ceiling }

Die nicht gecachten Input-Token des Aufrufs, bepreist mit dem Cache-Read-Preis des Modells statt mit seinem Input-Preis, jede Modalität (Text, Audio, Bild, Video) zu ihren eigenen Preisen: eine Obergrenze dafür, was Prompt-Caching einsparen könnte. Wird nur für bepreiste Aufrufe ausgegeben, die keine Embeddings sind, und nur, wenn der Wert über null liegt.

| `cache_price` | Bedeutung |
|---|---|
| `known` | das Modell hat einen Cache-Read-Preis |
| `assumed_free` | es hat keinen, daher entspricht die Grenze den vollen Input-Kosten |

### Nicht bepreiste Token { #unpriced-tokens }

| `reason` | Der Aufruf konnte nicht bepreist werden, weil |
|---|---|
| `unknown_model` | der Modellname fehlt oder nicht in der Tabelle steht |
| `missing_price` | ein Preis, den der Aufruf benötigt, fehlt oder abgelaufen ist |
| `unsupported_modifier` | es für das Service-Tier, die Geschwindigkeit oder den Geo-Modifikator des Aufrufs keinen Preis gibt |
| `inconsistent_usage` | die als aus dem Cache gelesen gemeldeten Token die Prompt-Summe übersteigen, zu der sie gehören |
