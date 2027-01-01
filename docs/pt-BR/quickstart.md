<!-- translated from docs/en/quickstart.md, git blob a0e565dee7f5 -->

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

Cada chamada ao LLM gera uma linha, com o modelo, as contagens de tokens, o Pod que a fez e o seu custo de tabela:

```
LLM SUCCESS | PID: 23326 | Model: claude-sonnet-4-5 | Transport: tls | Latency: 0.01s | Tokens: 1900 (Prompt: 1500, Compl: 400, Cache read: 0, Cache write: 0) | Pod: team-b/support-bot-5cc7dbd5d8-gl8nx | List cost: $0.0105
```

`List cost` é uma estimativa pelos preços de tabela dos provedores, ou pelos [seus próprios preços](guides/prices.md) onde você os definiu, [não o valor da sua fatura](cost.md#comparing-with-your-bill). `no price known` significa que o agente não tem um preço para a chamada, não que ela foi gratuita.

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
