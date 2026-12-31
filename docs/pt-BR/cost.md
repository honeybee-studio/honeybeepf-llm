<!-- translated from docs/en/cost.md, git blob 68eb8acec654 -->

# Custos e preços { #cost-and-prices }

!!! note ""
    Esta página é uma tradução do original em inglês. Se houver diferença, vale o [original em inglês](https://honeybee-studio.github.io/honeybeepf-llm/cost/).

Cada chamada registrada recebe um custo estimado em USD: a contagem de tokens dela multiplicada pelos preços do modelo.

## De onde vêm os preços { #where-prices-come-from }

- Uma **tabela de preços embutida** e datada, consultada pelo nome do modelo na resposta. Um nome datado como `claude-sonnet-4-5@20250929` corresponde ao seu modelo. Um modelo da OpenAI com fine-tuning, como `ft:gpt-4.1-mini-2025-04-14:acme::id`, recebe os preços de fine-tuning do seu snapshot base.
- **[Seus próprios preços](guides/prices.md)** por cima: modelos que faltam na tabela ou um desconto de contrato.
- Um modelo sem preço **nunca é registrado como $0**: os tokens dele vão para `honeybeepf_llm_unpriced_tokens_total`.

**Como um preço é escolhido**

| | |
|---|---|
| Por | o nome do modelo, não o host: Azure OpenAI, Bedrock, Vertex AI e endpoints regionais são precificados como a API do próprio provedor, então uma sobretaxa regional, como a de residência de dados da OpenAI (+10%), não é somada |
| Preços | os preços de tabela publicados pelos provedores; a entrada de cada provedor indica a página de preços dele e a data em que foi conferida |
| Não incluído | taxas de ferramentas por requisição, como busca na web |

Compare o custo com `honeybeepf_llm_unpriced_tokens_total` antes de confiar em um total.

!!! note
    As métricas de custo só aparecem quando há uma tabela de preços carregada. Uma tabela embutida rejeitada só gera um aviso no log, e o agente passa a rodar sem elas.

## Comparar com a sua fatura { #comparing-with-your-bill }

O custo é o preço de tabela vezes os tokens, antes do que a sua conta desconta: créditos, descontos por uso comprometido ou por volume e níveis gratuitos. Compare-o com o valor da fatura antes de créditos e descontos, ou coloque os preços do seu contrato em [seus próprios preços](guides/prices.md). Chamadas que o agente não vê, como as feitas de fora do cluster com a mesma chave, estão na fatura, mas não nas métricas.

A partir de 12/01/2027, os modelos Gemini 4 cobram as escritas em cache a 1,25 vez o preço de entrada. As respostas informam os tokens lidos do cache, mas não os gravados nele, então cada token gravado é contado pelo preço de entrada normal em vez de 1,25 vez, e as métricas ficam abaixo da fatura. Uma requisição que desliga as escritas em cache paga o preço de entrada normal, e então os dois coincidem.

Gasto por namespace em um período de cobrança, para comparar com a fatura (no painel de custos, escolha o intervalo "This month" do Grafana para os painéis de intervalo):

```promql
sum by (target_namespace) (increase(honeybeepf_llm_cost_usd_total[30d]))
```

Inclui só os dados que o Prometheus ainda guarda: 35 dias na instalação incluída; veja [por quanto tempo ele guarda os dados](install.md#how-long-the-bundled-prometheus-keeps-data).

## Gasto por carga de trabalho { #spend-per-workload }

```promql
sum by (target_namespace, target_workload_name) (rate(honeybeepf_llm_cost_usd_total[5m])) * 60
```

USD por minuto, por namespace e carga de trabalho.

## Chamadas que passam por um gateway { #calls-through-a-gateway }

Uma chamada que passa por um gateway dentro do cluster (LiteLLM, um proxy da empresa) é feita duas vezes: pela aplicação até o gateway e pelo gateway até o provedor. Quando o agente registra as duas, cadastre o gateway como um [provedor](guides/custom-providers.md) com `gateway: true`, para distinguir os dois registros:

| Registro | Rótulos | Use para |
|---|---|---|
| aplicação → gateway | o Pod da aplicação, `hop="gateway"` | gasto por equipe ou carga de trabalho |
| gateway → provedor | o Pod do gateway, sem `hop` | gasto total: o modelo e o uso informados pelo próprio provedor |

As séries de cada carga de trabalho são as próprias chamadas dela, então o gasto por namespace ou carga de trabalho não precisa de filtro, e o gateway aparece como mais uma carga de trabalho. Somando todas as cargas de trabalho sem o salto do gateway, cada chamada é contada uma vez só:

```promql
sum(increase(honeybeepf_llm_cost_usd_total{hop!="gateway"}[1d]))
```

O dashboard de custos incluído faz isso nos totais e nos painéis por modelo, por modalidade e por operação.

!!! warning
    Defina `gateway: true` apenas para um gateway cujas chamadas aos provedores este agente registra: um que rode nos nós do cluster e chame os provedores via TLS ou por uma entrada `plaintext`. Para um gateway fora do cluster, o registro dele é o único, e o filtro acima o descartaria.

## As métricas de custo { #the-cost-metrics }

| Métrica | O que conta | Rótulos extras |
|---|---|---|
| `honeybeepf_llm_cost_usd_total` | o custo de cada chamada, em USD | `cost_type`, `price_table_version` |
| `honeybeepf_llm_cache_savings_ceiling_usd_total` | quanto, no máximo, o cache de prompt poderia ter economizado | `cache_price`, `price_table_version` |
| `honeybeepf_llm_unpriced_tokens_total` | tokens de chamadas que não puderam ser precificadas | `reason`, `price_table_version` |

As três têm os rótulos por chamada (`model`, `status`, `attempt`, `target_namespace`, `target_pod_name`, `target_workload_kind`, `target_workload_name`), mas não `transport` nem `operation`. Os contadores em USD não têm unidade, então o exportador não acrescenta uma ao nome.

Uma série nova começa em 0, para que `increase()` conte também a primeira chamada dela. O custo dessa chamada aparece cerca de 3 minutos depois; veja [Uma série nova começa em 0](metrics.md#a-new-series-starts-at-0).

### `cost_type`: como o custo é dividido { #cost_type-how-the-cost-is-split }

Como na fatura de um provedor. Uma parte igual a zero não é somada, então uma chamada só tem as séries que usou.

| `cost_type` | Cobrado por |
|---|---|
| `input` | tokens de prompt que não foram lidos do cache nem gravados nele |
| `cache_read` | tokens de prompt servidos a partir do cache do provedor |
| `cache_write` | tokens de prompt gravados no cache do provedor; em um modelo sem preço de gravação em cache, eles fazem parte de `input` |
| `output` | todos os tokens de completion, incluindo os tokens de raciocínio |
| `agent_session` | quanto cresceu o custo de tabela de uma [sessão de Managed Agents](metrics.md#managed-agents-sessions): seus tokens de modelo, tempo de execução e ferramentas do servidor aos preços de tabela da Anthropic, como a sessão informa. Estas linhas não têm `price_table_version` |

### `attempt`: atendida ou recusada { #attempt-served-or-declined }

| `attempt` | A chamada |
|---|---|
| `served` | o provedor a atendeu |
| `declined` | uma tentativa anterior de fallback do lado do servidor que o provedor cobrou, mas desviou para outro destino: só tokens e custo, sem contagem de requisições nem latência |
| `advisor` | uma chamada à ferramenta advisor da Anthropic dentro da chamada atendida, sob o modelo advisor e cobrada pelos preços dele: só tokens e custo, sem contagem de requisições nem latência |
| `compaction` | um resumo da conversa que o Claude escreveu no servidor (compactação), sob o modelo da chamada atendida e cobrado pelos preços dele: só tokens e custo, sem contagem de requisições nem latência. Uma requisição que pede só o resumo conta como uma chamada `served` com 0 tokens |
| `interrupted` | uma resposta em streaming cortada antes do usage final, como uma requisição cancelada: só os tokens que o provedor havia informado até então e o custo deles, sem contagem de requisições nem latência; a chamada em si é contada como [não registrada](metrics.md#calls-seen-but-not-recorded) |

Uma linha `interrupted` contém só os números que o provedor enviou antes do corte. O Claude envia primeiro os tokens de entrada e de cache e, por último, a contagem final de saída, então falta a maior parte da saída de uma resposta cancelada (o primeiro evento traz só um pequeno valor inicial). O Gemini envia contagens com seus chunks. A OpenAI envia o usage só no final, então uma chamada assim não tem linha. A Anthropic [cobra](https://support.claude.com/en/articles/8977456-how-do-i-pay-for-my-claude-api-usage) uma requisição que ia ser concluída com sucesso quando o cliente se desconectou, e o Google [pode cobrar](https://aistudio.google.com/docs/billing) um stream cancelado depois do primeiro chunk, por isso essas linhas fazem parte dos totais; nenhuma das duas páginas diz que o valor registrado é o cobrado. Em HTTP/2, uma chamada que terminou também pode aparecer como `interrupted` quando o fim da resposta se perdeu na captura. `{attempt!="interrupted"}` deixa essas linhas de fora, mas não as linhas `declined`, `advisor` e `compaction` que as mesmas chamadas possam ter.

Chamadas registradas como erro não geram custo.

### `price_table_version` { #price_table_version }

A `version` da tabela embutida, com `+custom-<hash>` acrescentado quando seus preços são mesclados sobre ela. Uma mudança de preço aparece como uma nova série.

### Teto de economia com cache { #cache-savings-ceiling }

Os tokens de entrada não cacheados da chamada, calculados pelo preço de leitura de cache do modelo em vez do preço de entrada, cada modalidade (texto, áudio, imagem, vídeo) pelos próprios preços: um limite superior do que o cache de prompt poderia economizar. Emitido apenas para chamadas precificadas que não sejam de embeddings, e apenas quando maior que zero.

| `cache_price` | Significado |
|---|---|
| `known` | o modelo tem um preço de leitura de cache |
| `assumed_free` | ele não tem, então o limite é o custo total de entrada |

### Tokens sem preço { #unpriced-tokens }

| `reason` | A chamada não pôde ser precificada porque |
|---|---|
| `unknown_model` | o nome do modelo estava ausente ou não constava na tabela |
| `missing_price` | um preço de que a chamada precisa está ausente ou passou do último dia de validade |
| `unsupported_modifier` | o service tier, a velocidade ou o modificador geográfico da chamada não tem preço |
| `inconsistent_usage` | os tokens informados como lidos do cache excedem o total do prompt do qual fazem parte |
