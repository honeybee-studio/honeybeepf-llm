<!-- translated from docs/en/faq.md, git blob a8f18dd83a6c -->

# FAQ { #faq }

!!! note ""
    Diese Seite ist eine Übersetzung des englischen Originals. Bei Abweichungen gilt das [englische Original](https://honeybee-studio.github.io/honeybeepf-llm/faq/).

## Muss ich meine Apps ändern? { #do-i-have-to-change-my-apps }

Nein. Apps rufen den Anbieter weiterhin direkt mit ihren eigenen SDKs und Schlüsseln auf. Sie müssen keine Basis-URL ändern, keine Bibliothek importieren und nichts neu deployen. Siehe [Funktionsweise](how-it-works.md).

## Liegt es im Anfragepfad oder bremst es meine Aufrufe aus? { #does-it-sit-in-the-request-path-or-slow-my-calls-down }

Nein. Der Agent liest Kopien der TLS-Puffer auf dem Node; Anfragen gehen genau wie vorher an den Anbieter, und nichts wartet auf den Agenten. Die TLS-Probes laufen bei jedem TLS-Lese- und Schreibvorgang im aufrufenden Thread, und kleine Hooks laufen bei jedem Öffnen einer Datei, jedem Prozessstart und -ende auf dem Node; beides kostet dort etwas CPU und Latenz. Diese Kosten, den CPU- und Speicherverbrauch des Agenten selbst sowie die Auswirkung auf den Durchsatz unter Last misst der [Overhead-Benchmark](benchmark.md); die Kernel, auf denen er läuft, stehen unter [Was wird auf den Nodes benötigt?](#what-does-it-need-on-the-nodes)

## Liest es meine Prompts und API-Schlüssel? { #does-it-read-my-prompts-and-api-keys }

Die Probes kopieren die entschlüsselten Bytes jedes Aufrufs in den Speicher des Agenten auf dem Node, wie es jedes Werkzeug tun muss, das TLS mitliest. Der Agent liest daraus die Usage-Felder aus und verwirft sie dann: Prompts, Antworten, API-Schlüssel und Header außer dem Hostnamen werden nie exportiert oder geloggt. Die [Sicherheitsprüfung](security-review.md#3-data-handling) führt Feld für Feld auf, was exportiert und geloggt wird.

## Ist ein Agent, der auf jedem Node Klartext liest, ein Risiko? { #is-an-agent-that-reads-plaintext-on-every-node-a-risk }

Es ist eine Vertrauensentscheidung, wie bei jedem Monitoring- oder Sicherheits-Agenten auf Node-Ebene: Mit seinen Rechten könnte er den Speicher jedes Prozesses auf seinem Node lesen. Was er damit tut, ist eng begrenzt: Er exportiert nur Metriken, loggt keinen Body, keinen Schlüssel und keinen Header außer dem Hostnamen und öffnet keinen lauschenden Port. Seine Images und Charts (ab 0.3.1) und Release-Binaries (ab 0.4.0) sind mit keyless cosign signiert, und die Images tragen eine SBOM und Build-Provenienz, sodass Sie prüfen können, was Sie ausführen ([Prüfen](verify.md)). Die [Sicherheitsprüfung](security-review.md) führt jeden Hook, jedes Recht und jede bekannte Lücke auf.

## Wie genau sind die Zahlen? { #how-accurate-are-the-numbers }

Die Token-Zahlen stammen vom Anbieter selbst: Der Agent liest die Usage-Felder jeder Antwort, einschließlich Cache- und Reasoning-Token, und jede Änderung am Agenten wird gegen aufgezeichnete Anbieterantworten geprüft ([Genauigkeitsprüfung](accuracy.md)). Die Kosten sind eine Schätzung: diese Token multipliziert mit einer datierten Preistabelle, die sich mit Ihren Vertragspreisen überlagern lässt ([Kosten und Preise](cost.md)). Ohne Ihre Preise ist das der Listenpreis vor Guthaben und Rabatten, also nicht der Betrag auf Ihrer Rechnung: [Vergleich mit der Rechnung](cost.md#comparing-with-your-bill) sagt, womit Sie ihn vergleichen, und ein Abgleich mit echten Abrechnungsdaten steht noch aus ([#94](https://github.com/honeybee-studio/honeybeepf-llm/issues/94)). Aufrufe, die der Agent gesehen, aber nicht lesen konnte, werden mit Grund gezählt statt stillschweigend verworfen.

## Welche Anbieter, Sprachen und Protokolle werden abgedeckt? { #which-providers-languages-and-protocols-does-it-cover }

OpenAI, Anthropic, Gemini, Bedrock, Azure OpenAI, Vertex AI, Meta und viele OpenAI-kompatible APIs, aus Python, Node.js, Go, curl und allem anderen, das OpenSSL oder GnuTLS verwendet, über HTTP/1.1 und HTTP/2 mit Streaming sowie OpenAI Realtime, Responses und Gemini Live über WebSocket. Noch nicht: Java, NSS, Go vor 1.20, andere WebSocket-APIs und HTTP/3; rustls und ein ins Programm eingebautes BoringSSL oder aws-lc (Claude Code, Codex) nur mit den experimentellen [Probes für eingebautes TLS](guides/built-in-tls.md). Die vollständige Matrix steht unter [Was unterstützt wird](providers.md), und [eine Metrik](guides/coverage.md) listet die Workloads in Ihrem Cluster auf, die nicht erfasst werden.

## Was sieht es nicht? { #what-does-it-not-see }

Alles, was nicht auf einem Node mit dem Agenten läuft: Aufrufe mit demselben Schlüssel von Laptops, von CI-Runnern außerhalb des Clusters oder aus anderen Clustern, und gehostete Coding-Agenten, die auf den Servern ihres Herstellers laufen. Eine Claude-Managed-Agents-Session führt ihre Modellaufrufe auf Seiten von Anthropic aus; der Agent erfasst, um wie viel die laufenden Summen der Session gewachsen sind, nur wenn sie bei einem Pod auf dem Node ankommen, in der Antwort, die die Session anlegt, und im Event-Stream der Session ([Managed-Agents-Sessions](metrics.md#managed-agents-sessions)). Auf dem Node selbst werden Programme mit einem TLS-Stack, der noch nicht geprobt wird, nicht erfasst (siehe die Antwort oben), und [eine Metrik](guides/coverage.md) markiert die Workloads, die darunter sein können.

## Wir betreiben bereits ein LLM-Gateway wie LiteLLM. Brauchen wir das hier? { #we-already-run-an-llm-gateway-such-as-litellm-do-we-need-this }

Für alles, was im Aufrufpfad passiert, ist ein Gateway das bessere Werkzeug: Aufrufe über einem Budget ablehnen, Routing und Failover, Caching und die Anbieterschlüssel verwahren, sodass Apps sie nie sehen. Der Agent erfasst nur, außerhalb des Aufrufpfads, und kann daher keinen Aufruf stoppen; er sieht aber auch die Aufrufe, die am Gateway vorbeigehen, etwa direkte SDK-Aufrufe und Coding-Agenten wie Claude Code mit den experimentellen [Probes für eingebautes TLS](guides/built-in-tls.md), und versieht jeden mit dem Pod, der ihn abgesetzt hat, ohne Änderung an den Apps. Beides lässt sich kombinieren: Tragen Sie ein Gateway im Cluster als [Anbieter](guides/custom-providers.md) mit `gateway: true` ein (und `plaintext`, wenn Apps es über einfaches HTTP aufrufen), dann wird der Aufruf der App an das Gateway unter dem Pod der App mit `hop="gateway"` erfasst, und die Summen im Dashboard lassen ihn weg, sodass jeder Aufruf einmal zählt ([Aufrufe über ein Gateway](cost.md#calls-through-a-gateway)).

## Warum nicht die Nutzungs-Dashboards der Anbieter verwenden? { #why-not-use-the-providers-usage-dashboards }

Sie teilen die Ausgaben nach Projekt, Workspace, API-Schlüssel oder Nutzer auf: nach der Identität, die den Aufruf gemacht hat, nicht nach dem Workload; eine Aufteilung nach Workload braucht dort einen Schlüssel oder ein Projekt pro Workload oder Tags an jedem Aufruf. Wenn sich mehrere Dienste einen Schlüssel teilen oder Agenten in der CI unter einem einzigen Service-Account laufen, können sie nicht sagen, welcher Namespace oder Pod das Geld ausgegeben hat. Der Agent versieht jeden Aufruf mit seinem Namespace, seinem Pod und dem besitzenden Workload; die Daten des Anbieters bleiben die Rechnung, gegen die Sie prüfen.

## Kann es ausufernde Ausgaben stoppen? { #can-it-stop-runaway-spend }

Allein nicht: Es liegt nicht im Aufrufpfad, erfasst also einen Aufruf, kann ihn aber nicht ablehnen. Das Chart bringt Prometheus-Alertregeln für ein tägliches USD-Budget pro Namespace mit, das Sie festlegen: `LLMSpendPaceOverBudget` feuert, wenn das Tempo der letzten Stunde es binnen eines Tages überschreiten würde, `LLMSpendOverBudget`, wenn die letzten 24 Stunden es überschritten haben, und `LLMSpendSpike`, wenn eine Stunde ein Mehrfaches derselben Stunde von gestern kostet ([Alerts](alerts.md)). Leiten Sie sie an Ihren Alertmanager weiter, und nutzen Sie die Ausgabenlimits des Anbieters oder ein Gateway, um Aufrufe abzulehnen.

## Sollten wir Teams nach Token-Zahlen ranken? { #should-we-use-token-counts-to-rank-teams }

Wir würden es nicht tun. Der Agent ist für die Kostenzuordnung gebaut: welcher Namespace, welcher Workload und welches Modell Geld ausgibt, für Showback, Budgets und um Verschwendung zu finden, etwa verpasstes Prompt-Caching. Er ordnet Aufrufe Pods und Workloads zu, nicht Personen, und die Token-Menge sagt wenig über den Wert der Arbeit: Ein Ranking nach Token belohnt, mehr auszugeben.

## Was wird auf den Nodes benötigt? { #what-does-it-need-on-the-nodes }

Linux 5.10 oder neuer oder ein RHEL-Kernel 8.10, 9.6 oder 9.7, mit BTF, auf x86-64 oder arm64. Der Agent ist kein privilegierter Container, reicht aber über den ganzen Node: Er teilt den PID-Namespace des Hosts (`hostPID`) und fügt `BPF`, `PERFMON`, `SYS_ADMIN`, `SYS_PTRACE` und `DAC_READ_SEARCH` hinzu (auf älteren Kernels auch `NET_ADMIN` und `SYS_RESOURCE`), womit er den Speicher jedes Prozesses und jede Datei auf dem Node lesen kann. Jede davon ist unter [Installation](install.md#permissions-and-resources) und in der [Sicherheitsprüfung](security-review.md#2-privileges) erklärt. Er läuft nur auf Linux-Nodes und nicht dort, wo DaemonSets mit diesen Einstellungen abgelehnt werden, etwa auf EKS Fargate und GKE Autopilot.

## Funktioniert es ohne Kubernetes? { #does-it-work-without-kubernetes }

Ja, als Binary auf einem Linux-Host, gebaut ohne das Feature `k8s`; die Metriken tragen dann keine Labels für Namespace, Pod oder Workload. Siehe [Ohne Kubernetes ausführen](run-binary.md).

## Wo melde ich einen Bug oder wünsche mir einen Anbieter? { #where-do-i-report-a-bug-or-ask-for-a-provider }

In den [GitHub Issues](https://github.com/honeybee-studio/honeybeepf-llm/issues).
