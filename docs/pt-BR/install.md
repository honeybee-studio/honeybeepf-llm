<!-- translated from docs/en/install.md, git blob d5c2cdf15cce -->

# Instalação { #install }

!!! note ""
    Esta página é uma tradução do original em inglês. Se houver diferença, vale o [original em inglês](https://honeybee-studio.github.io/honeybeepf-llm/install/).

O [Início rápido](quickstart.md) instala só o agente e lê as chamadas no log dele. Esta página o instala junto com o pipeline de métricas: o agente envia métricas OpenTelemetry para um Collector, que o Prometheus coleta, e os [dashboards do Grafana](grafana/README.md) leem do Prometheus.

## Agente, Collector e Prometheus { #agent-collector-and-prometheus }

Requer um cluster Kubernetes cujos nós rodem um kernel Linux 5.10+ ou RHEL 8.10 / 9.6 / 9.7, `kubectl` e Helm 3. Estes passos instalam a versão mais recente, v0.7.0, com um Prometheus e um OpenTelemetry Collector incluídos. Cada versão publica os três charts em `oci://ghcr.io/honeybee-studio/charts` com o seu próprio número de versão, então use o mesmo `--version` em todos.

GKE Autopilot e EKS Fargate não são compatíveis: o Autopilot bloqueia o acesso ao host de que o agente precisa, e o Fargate não executa DaemonSets. Se o seu cluster impõe o Pod Security, o namespace do agente precisa do nível `privileged`. Depois de criar o namespace, adicione o rótulo: `kubectl label namespace honeybeepf pod-security.kubernetes.io/enforce=privileged`.

```bash
kubectl create namespace honeybeepf
helm install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317
```

Acompanhe as chamadas ao LLM à medida que acontecem:

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

O comando acompanha o agente em todos os nós, até 50 (aumente `--max-log-requests` se houver mais). O [Início rápido](quickstart.md#2-watch-the-calls) explica o que cada tipo de linha significa.

```
[pod/honeybeepf-llm-9xpjt/honeybeepf-llm] 2026-12-31T09:09:35.286973Z  INFO honeybeepf_llm::probes::builtin::llm::processor::background: LLM SUCCESS | PID: 23326 | Model: claude-sonnet-4-5 | Transport: tls | Latency: 0.01s | Tokens: 1900 (Prompt: 1500, Compl: 400, Cache read: 0, Cache write: 0) | Pod: team-b/support-bot-5cc7dbd5d8-gl8nx | List cost: $0.0105
```

O Prometheus incluído é o Service `honeybeepf-llm-prometheus-server` (porta 80) no namespace `honeybeepf`; a [referência de métricas](metrics.md) traz exemplos de consultas, e [Dashboards do Grafana](grafana/README.md) mostra como carregar o dashboard de custos.

Ele carrega as [regras de alerta](alerts.md) do ConfigMap `honeybeepf-llm-alert-rules` do chart do agente, então os orçamentos e os demais valores `alerts.*` definidos no chart do agente chegam a ele, mas só enquanto os dois charts estiverem no mesmo namespace (charts posteriores à 0.6.0).

### Ver o custo por namespace { #see-the-cost-per-namespace }

Cerca de 3 minutos depois das primeiras chamadas (cada série nova [começa em 0](metrics.md#a-new-series-starts-at-0) por 90 segundos, o agente exporta a cada 30 segundos e o Prometheus coleta a cada minuto), consulte no Prometheus incluído o custo estimado em USD por namespace chamador na última hora. Encaminhe a porta dele e deixe este comando rodando:

```bash
kubectl -n honeybeepf port-forward svc/honeybeepf-llm-prometheus-server 9090:80
```

Quando ele mostrar `Forwarding from`, rode a consulta em um segundo terminal (ela usa `jq`):

```bash
curl -sS localhost:9090/api/v1/query --data-urlencode \
  'query=sum by (target_namespace) (increase(honeybeepf_llm_cost_usd_total[1h]))' \
  | jq -r '.data.result[] | "\(.metric.target_namespace)\t$\(.value[1])"'
```

Cada linha é um namespace e o seu gasto em USD pelos preços de tabela da [tabela de preços](cost.md), por exemplo:

```
team-b  $0.7763023104070405
team-a  $0.3274003639177544
team-c  $0.06609820396581687
```

Se nada aparecer, nenhuma chamada com preço chegou ao Prometheus ainda; tente de novo em um minuto. Chamadas a modelos sem preço são contadas, em vez disso, em `honeybeepf_llm_unpriced_tokens_total`.

### Por quanto tempo o Prometheus incluído guarda os dados { #how-long-the-bundled-prometheus-keeps-data }

O Prometheus incluído guarda 35 dias de métricas, no máximo 7 GB, em um volume de 8Gi da StorageClass padrão do cluster, então um mês de gastos sobrevive a uma reinicialização do Prometheus. Com a coleta a cada minuto, uma série ocupa cerca de 100 KB em 35 dias, então 10.000 séries precisam de cerca de 1 GB; `target_pod_name` faz o número crescer à medida que pods surgem e somem.

Em um cluster sem StorageClass padrão, o volume fica em `Pending` e o Prometheus não inicia. Informe uma classe ou, em um cluster de testes, guarde os dados só até o pod reiniciar. O comando funciona tanto em uma primeira instalação quanto em uma cujo volume já está em `Pending`:

```bash
helm upgrade --install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf \
  --set prometheus.server.persistentVolume.storageClass=<class>
# ou, dados perdidos quando o pod reinicia:
#   --set prometheus.server.persistentVolume.enabled=false
```

Se ele falhar com `spec is immutable`, o volume foi criado com outra classe. Rode `helm uninstall honeybeepf-llm-prometheus -n honeybeepf`, que apaga esse volume e todos os dados nele, e depois rode o comando de novo.

Para guardar mais de um mês, aumente juntos `prometheus.server.retention`, `prometheus.server.retentionSize` e `prometheus.server.persistentVolume.size`, ou envie as métricas para um armazenamento de longo prazo (Thanos, Mimir, VictoriaMetrics) com o `remote_write` do Prometheus.

### Atualizar o Prometheus incluído para o Prometheus 3 { #upgrading-the-bundled-prometheus-to-prometheus-3 }

Os charts posteriores à 0.6.0 incluem o Prometheus 3 em vez do Prometheus 2.48. O `helm upgrade` mantém o volume e os dados nele, e as regras de alerta e os dashboards funcionam como antes. Verifique primeiro estes pontos:

- Voltar ao chart 0.6.0 pode causar perda de dados: o Prometheus 3 grava blocos de dados que só o Prometheus 2.55 ou posterior consegue ler, e o chart 0.6.0 roda o 2.48. Faça um snapshot do volume antes de atualizar se houver chance de você reverter a atualização.
- Percentis de latência em uma janela que abrange a atualização podem ficar errados, porque o Prometheus 3 armazena o rótulo de bucket do histograma `le="1"` como `le="1.0"`; eles voltam a ficar certos assim que a janela não cobrir mais a atualização.
- Suas próprias consultas e regras: no Prometheus 3, `.` em uma expressão regular também casa com uma quebra de linha, um intervalo como `[5m]` não inclui mais uma amostra exatamente no seu início, e `holt_winters` agora é `double_exponential_smoothing`, disponível apenas com `--enable-feature=promql-experimental-functions`. Veja o [guia de migração para o Prometheus 3](https://prometheus.io/docs/prometheus/latest/migration/).
- Seus próprios jobs de coleta: uma lista em `prometheus.serverFiles."prometheus.yml".scrape_configs` agora é adicionada depois dos jobs padrão do chart em vez de substituí-los. Mova seus jobs para o mapa `prometheus.scrapeConfigs` ou defina `prometheus.scrapeConfigs: null` para manter apenas a sua lista.
- Seus próprios relabelings: os jobs para Services anotados e para o servidor de API agora descobrem alvos por meio de EndpointSlices, então um relabeling que lê rótulos `__meta_kubernetes_endpoint_*` ou `__meta_kubernetes_endpoints_*` precisa ler os rótulos `__meta_kubernetes_endpointslice_*` em vez disso (por exemplo, `__meta_kubernetes_endpointslice_port_name`). A coleta de um alvo que responde sem um cabeçalho `Content-Type` válido agora falha.

## Um coletor fora do cluster { #a-collector-outside-the-cluster }

Para enviar métricas a um coletor fora do cluster, use TLS e, se o coletor exigir, um cabeçalho de autenticação:

```bash
kubectl -n honeybeepf create secret generic otel-ca --from-file=ca.crt=./collector-ca.crt   # only for a private CA
kubectl -n honeybeepf create secret generic otel-auth --from-literal=headers='authorization=Bearer <token>'
helm upgrade --install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values \
  --set output.otlp.endpoint=https://otel.example.com:4317 \
  --set output.otlp.caSecret=otel-ca \
  --set output.otlp.headersSecret.name=otel-auth --set output.otlp.headersSecret.key=headers
```

`--reset-then-reuse-values` (Helm 3.14 ou posterior) mantém os valores que você definiu antes e pega todo o resto do chart que você instala agora, então um chart mais novo roda a própria imagem; `--reuse-values` manteria o digest de imagem do chart anterior.

Um endpoint `https://` é validado com a CA definida em `caSecret` ou, se ela não existir, com as CAs raiz do sistema; `host:port` e `http://` continuam sem criptografia.

## kube-prometheus-stack { #kube-prometheus-stack }

O Prometheus Operator coleta o que um ServiceMonitor indica e carrega regras de um PrometheusRule, ambos selecionados pelo rótulo `release` do seu release do kube-prometheus-stack. Deixe de fora o Prometheus incluído e ative os dois (charts posteriores à 0.6.0):

```bash
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf \
  --set opentelemetry-collector.serviceMonitor.enabled=true \
  --set opentelemetry-collector.serviceMonitor.extraLabels.release=kube-prometheus-stack
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317 \
  --set alerts.prometheusRule.enabled=true \
  --set alerts.prometheusRule.labels.release=kube-prometheus-stack
```

O ServiceMonitor coleta a porta `prometheus` do Collector, a 8889. Para usar em vez disso um Collector que você já executa, aponte `output.otlp.endpoint` para ele: o exporter `prometheus` dele armazena os nomes de métricas do agente como estão, desde que o `namespace` do exporter fique sem definir.

## Permissões e recursos { #permissions-and-resources }

O agente precisa de `hostPID` e das capabilities `BPF`, `PERFMON`, `SYS_ADMIN`, `SYS_PTRACE`, `DAC_READ_SEARCH`, `NET_ADMIN` e `SYS_RESOURCE`, e solicita 50m de CPU / 128Mi por nó (limites de 1 CPU / 1Gi); veja [`values.yaml`](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/honeybeepf-llm/values.yaml).

Duas dessas capabilities só são necessárias em kernels mais antigos. O chart as concede para que uma única instalação funcione em todos os nós; se todos os seus nós rodarem um kernel mais novo, você pode removê-las:

| Capability | Necessária quando um nó roda | Por quê | Pode ser removida quando todos os nós rodam |
|---|---|---|---|
| `NET_ADMIN` | um kernel anterior ao 6.9 | o agente cria um socket map na inicialização, mesmo com a captura de texto em claro desligada, e esses kernels exigem `NET_ADMIN` para isso | 6.9 ou posterior |
| `SYS_RESOURCE` | um kernel anterior ao 5.11 | esses kernels contam a memória dos maps BPF no limite de memlock, que o agente aumenta na inicialização | 5.11 ou posterior |

Definir a lista substitui a lista padrão inteira, então mantenha as outras cinco. Por exemplo, se todos os nós rodam 6.9 ou posterior:

```yaml
securityContext:
  capabilities:
    add: [BPF, PERFMON, SYS_ADMIN, SYS_PTRACE, DAC_READ_SEARCH]
```

Se faltar uma capability de que o kernel do nó precisa, o agente encerra na inicialização com `Operation not permitted` ao criar um map. Sem `DAC_READ_SEARCH` ele inicia, mas não registra um programa que roda como usuário não root e cujo arquivo de biblioteca TLS foi apagado: Java com netty-tcnative, que apaga a biblioteca depois de carregá-la, ou um programa que continua rodando depois que uma atualização de pacotes substituiu a biblioteca.

## Atualização { #upgrade }

Estes passos atualizam os três charts instalados acima. Eles foram testados a partir da 0.7.0; a partir da 0.6.0 ou anterior, leia também [Atualizar o Prometheus incluído para o Prometheus 3](#upgrading-the-bundled-prometheus-to-prometheus-3).

Antes de atualizar a partir da 0.7.0, verifique estes pontos:

- Os valores que você mesmo definiu em `opentelemetry-collector.config` precisam ir para `opentelemetry-collector.alternateConfig`; caso contrário, são ignorados sem nenhum erro. Veja [Alterar a configuração do coletor (em inglês)](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/README.md#changing-the-collectors-configuration).
- O agente precisa de uma nova capability, `DAC_READ_SEARCH` ([para que serve](#permissions-and-resources)). Adicione-a à política que restringe capabilities por uma lista de permitidas, se houver uma, e ao seu próprio `securityContext.capabilities.add`, se você definiu essa lista.
- Um namespace que impõe o nível de Pod Security `baseline` ou `restricted` precisa antes de `privileged`; caso contrário, o agente antigo é removido e o novo não consegue iniciar. Execute o comando de rótulo [acima](#agent-collector-and-prometheus) com `--overwrite`.

Depois, atualize os charts com o Helm 3.14 ou posterior. Deixe de fora os charts que você não instalou:

```bash
helm upgrade honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values
```

`--reset-then-reuse-values` mantém os valores que você definiu e pega o resto do chart novo. Não use `--reuse-values`: ele mantém o digest de imagem do chart antigo, o que deixaria o agente antigo rodando. Os charts do agente posteriores à 0.7.0 interrompem uma atualização assim com um erro que indica a flag certa.

Verifique qual versão está rodando:

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix --tail=-1 | grep 'honeybeepf-llm starting'
```

A primeira linha de log de cada agente tem `version=`, que deve ser a versão que você instalou. O `helm list` não mostra isso: ele exibe a versão do chart, não a do agente que está rodando.

Uma atualização perde algumas chamadas. Medido em um único nó k3s:

- As chamadas de LLM feitas enquanto o agente de um nó é substituído, cerca de 10 segundos, não são registradas. Se o download da imagem for lento, esse tempo aumenta.
- Quando o pod do coletor é substituído, cerca de um minuto de chamadas e custo fica faltando nos dashboards: os contadores continuam avançando, mas `increase()` não enxerga esse incremento.

Para voltar atrás, execute `helm rollback honeybeepf-llm -n honeybeepf`, e o mesmo com o nome de cada outro chart que você queira retornar à versão anterior.

## Desinstalação { #uninstall }

```bash
helm uninstall honeybeepf-llm honeybeepf-llm-otel-collector honeybeepf-llm-prometheus -n honeybeepf
kubectl delete namespace honeybeepf
```

Antes de instalar uma versão, você pode [verificar as assinaturas dela](verify.md); para rodar uma imagem compilada a partir do seu próprio checkout, veja [Compilar a partir do código-fonte](build.md).
