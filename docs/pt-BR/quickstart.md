<!-- translated from docs/en/quickstart.md, git blob 7dd13f5df1e5 -->

# Início rápido { #quickstart }

!!! note ""
    Esta página é uma tradução do original em inglês. Se houver diferença, vale o [original em inglês](https://honeybee-studio.github.io/honeybeepf-llm/quickstart/).

Veja em poucos minutos as chamadas ao LLM de todos os Pods do seu cluster. Este guia instala só o agente e lê as chamadas no log dele; a [Instalação](install.md) adiciona o Prometheus, um OpenTelemetry Collector e o dashboard de custos do Grafana.

## Antes de começar { #before-you-start }

- Um cluster Kubernetes cujos nós rodem Linux 5.10 ou posterior, ou um kernel RHEL 8.10, 9.6 ou 9.7.
- `kubectl` e Helm 3.
- Pods que chamem um provedor de LLM via HTTPS a partir de Python, Node.js, Go, curl ou qualquer outra coisa que use OpenSSL. Ainda não tem tráfego de LLM? Comece pela [demo](demo.md).
- GKE Autopilot e EKS Fargate não são compatíveis: o Autopilot bloqueia o acesso ao host de que o agente precisa, e o Fargate não executa DaemonSets.
- Se o seu cluster impõe o Pod Security, o namespace do agente precisa do nível `privileged`. Depois de criar o namespace, adicione o rótulo: `kubectl label namespace honeybeepf pod-security.kubernetes.io/enforce=privileged`.

## 1. Instale o agente { #1-install-the-agent }

```bash
kubectl create namespace honeybeepf
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm -n honeybeepf
```

O chart roda um Pod do agente por nó, como um DaemonSet. Suas aplicações, os SDKs delas e as chaves de API continuam como estão.

## 2. Acompanhe as chamadas { #2-watch-the-calls }

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

Cada chamada ao LLM gera uma linha, com o modelo, as contagens de tokens e o Pod que a fez:

```
LLM SUCCESS | PID: 1686847 | Model: claude-test | Transport: tls | Latency: 0.00s | Tokens: 140 (Prompt: 125, Compl: 15, Cache read: 100, Cache write: 0) | Pod: team-b/support-bot-589db898dd-rv9ts
```

O comando acompanha o agente em todos os nós, até 50. Em um cluster maior, o `kubectl` para com um erro que informa isso; aumente `--max-log-requests`.

`LLM FAILED/ERROR` é uma chamada que não retornou tokens, com o status HTTP dela. `LLM UNPARSED` é uma chamada que o agente viu mas não conseguiu registrar, com o [motivo](troubleshooting.md#calls-are-seen-but-not-recorded). `attach_failed` indica uma biblioteca ou um programa ao qual o agente não conseguiu anexar suas probes. Não apareceu nenhuma linha? Veja [Solução de problemas](troubleshooting.md).

## 3. Próximos passos { #3-next }

- [Envie as métricas para o Prometheus e abra o dashboard de custos](install.md).
- [Verifique quais das suas cargas de trabalho o agente vê](guides/coverage.md).
- [Veja como as chamadas são precificadas](cost.md) e [adicione seus próprios preços](guides/prices.md).

Para remover:

```bash
helm uninstall honeybeepf-llm -n honeybeepf
kubectl delete namespace honeybeepf
```
