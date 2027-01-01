<!-- translated from docs/en/faq.md, git blob a8f18dd83a6c -->

# Perguntas frequentes { #faq }

!!! note ""
    Esta página é uma tradução do original em inglês. Se houver diferença, vale o [original em inglês](https://honeybee-studio.github.io/honeybeepf-llm/faq/).

## Preciso mudar minhas aplicações? { #do-i-have-to-change-my-apps }

Não. As aplicações continuam chamando o provedor diretamente, com os próprios SDKs e chaves. Não há URL base para mudar, biblioteca para importar nem deploy para refazer. Veja [Como funciona](how-it-works.md).

## Ele fica no caminho da requisição ou deixa minhas chamadas mais lentas? { #does-it-sit-in-the-request-path-or-slow-my-calls-down }

Não. O agente lê cópias dos buffers TLS no nó; as requisições vão para o provedor exatamente como antes, e nada espera pelo agente. As probes de TLS rodam na thread que faz a chamada, a cada leitura e escrita TLS, e pequenos hooks rodam a cada abertura de arquivo, início e fim de processo no nó; os dois acrescentam um pouco de CPU e de latência ali. Esse custo, a CPU e a memória do próprio agente e o efeito no throughput sob carga foram medidos no [benchmark de overhead](benchmark.md); os kernels em que ele roda estão em [Do que ele precisa nos nós?](#what-does-it-need-on-the-nodes)

## Ele lê meus prompts e chaves de API? { #does-it-read-my-prompts-and-api-keys }

As probes copiam os bytes descriptografados de cada chamada para a memória do agente no nó, como qualquer ferramenta que lê TLS precisa fazer. O agente os interpreta em busca dos campos de uso e os descarta: prompts, respostas, chaves de API e cabeçalhos que não sejam o nome do host nunca são exportados nem vão para o log. A [revisão de segurança](security-review.md#3-data-handling) diz o que é exportado e registrado no log, campo por campo.

## Um agente que lê texto puro em todos os nós não é um risco? { #is-an-agent-that-reads-plaintext-on-every-node-a-risk }

É uma decisão de confiança, como com qualquer agente de monitoramento ou de segurança no nível do nó: com os privilégios que tem, ele poderia ler a memória de qualquer processo do nó. O que ele faz com isso é restrito: exporta só métricas, não registra no log nenhum corpo, nenhuma chave e nenhum cabeçalho além do nome do host, e não abre nenhuma porta de escuta. As imagens e os charts (desde a 0.3.1) e os binários de release (desde a 0.4.0) são assinados com cosign keyless, e as imagens trazem um SBOM e a proveniência do build, então você pode conferir o que está rodando ([Verificar](verify.md)). A [revisão de segurança](security-review.md) lista cada hook, cada privilégio e cada lacuna conhecida.

## Qual a precisão dos números? { #how-accurate-are-the-numbers }

As contagens de tokens são as do próprio provedor: o agente lê os campos de uso de cada resposta, incluindo tokens de cache e de raciocínio, e cada mudança no agente é verificada contra respostas gravadas de provedores ([Verificação de precisão](accuracy.md)). O custo é uma estimativa: esses tokens multiplicados por uma tabela de preços datada, sobre a qual você pode aplicar seus preços de contrato ([Custos e preços](cost.md)). Sem os seus preços, é o preço de tabela antes de créditos e descontos, então não é o valor da sua fatura: [Comparar com a fatura](cost.md#comparing-with-your-bill) diz com o que comparar, e a verificação com dados de faturamento reais ainda está em aberto ([#94](https://github.com/honeybee-studio/honeybeepf-llm/issues/94)). Chamadas que o agente viu, mas não conseguiu ler, são contadas, com um motivo, em vez de descartadas em silêncio.

## Quais provedores, linguagens e protocolos ele cobre? { #which-providers-languages-and-protocols-does-it-cover }

OpenAI, Anthropic, Gemini, Bedrock, Azure OpenAI, Vertex AI, Meta e muitas APIs compatíveis com a OpenAI, a partir de Python, Node.js, Go, curl e qualquer outra coisa que use OpenSSL ou GnuTLS, via HTTP/1.1 e HTTP/2 com streaming, e OpenAI Realtime, Responses e Gemini Live via WebSocket. Ainda não: Java, NSS, Go anterior à 1.20, outras APIs WebSocket e HTTP/3; rustls e um BoringSSL ou aws-lc embutido no programa (Claude Code, Codex) só com as [sondas experimentais de TLS embutido](guides/built-in-tls.md). A matriz completa está em [O que é suportado](providers.md), e [uma métrica](guides/coverage.md) lista as cargas de trabalho do seu cluster que o agente não vê.

## O que ele não vê? { #what-does-it-not-see }

Nada que não rode em um nó com o agente: chamadas feitas com a mesma chave a partir de notebooks, de runners de CI fora do cluster ou de outros clusters, e agentes de programação hospedados que rodam nos servidores do fornecedor. Uma sessão do Claude Managed Agents executa as chamadas ao modelo do lado da Anthropic; o agente registra quanto os totais acumulados da sessão cresceram, só quando eles chegam a um Pod do nó, na resposta que cria a sessão e no fluxo de eventos dela ([Sessões do Managed Agents](metrics.md#managed-agents-sessions)). Dentro do nó, programas com uma pilha TLS que ainda não tem probes não são vistos (veja a resposta acima), e [uma métrica](guides/coverage.md) aponta as cargas de trabalho que podem estar entre eles.

## Já usamos um gateway de LLM como o LiteLLM. Precisamos disto? { #we-already-run-an-llm-gateway-such-as-litellm-do-we-need-this }

Para o que acontece no caminho da chamada, o gateway é a ferramenta melhor: recusar chamadas acima de um orçamento, roteamento e failover, cache, e guardar as chaves do provedor para que as aplicações nunca as vejam. O agente só registra, fora do caminho da chamada, então não consegue barrar uma chamada; ele também vê as chamadas que contornam o gateway, como chamadas diretas pelo SDK e agentes de programação como o Claude Code com as [sondas experimentais de TLS embutido](guides/built-in-tls.md), e marca cada uma com o Pod que a fez, sem nenhuma mudança nas aplicações. Os dois funcionam juntos: cadastre um gateway do cluster como [provedor](guides/custom-providers.md) com `gateway: true` (e `plaintext` se as aplicações o chamam por HTTP sem TLS), e a chamada da aplicação ao gateway é registrada sob o Pod da aplicação com `hop="gateway"`, que os totais do dashboard deixam de fora para que cada chamada conte uma vez só ([Chamadas por um gateway](cost.md#calls-through-a-gateway)).

## Por que não usar os painéis de uso dos provedores? { #why-not-use-the-providers-usage-dashboards }

Eles dividem o gasto por projeto, workspace, chave de API ou usuário: a identidade que fez a chamada, não a carga de trabalho; dividir por carga de trabalho ali exige uma chave ou um projeto por carga de trabalho, ou tags em toda chamada. Quando vários serviços compartilham uma chave, ou agentes de CI rodam com uma única conta de serviço, eles não conseguem dizer qual namespace ou Pod gastou. O agente marca cada chamada com o namespace, o Pod e a carga de trabalho dona dele; os dados do próprio provedor continuam sendo a fatura para conferir.

## Ele consegue barrar um gasto descontrolado? { #can-it-stop-runaway-spend }

Sozinho, não: ele não fica no caminho da chamada, então registra a chamada, mas não pode recusá-la. O chart traz regras de alerta do Prometheus sobre um orçamento diário em USD por namespace que você define: `LLMSpendPaceOverBudget` dispara quando, no ritmo da última hora, o orçamento seria ultrapassado em um dia, `LLMSpendOverBudget` quando as últimas 24 horas o ultrapassaram, e `LLMSpendSpike` quando uma hora custa várias vezes o mesmo horário de ontem ([Alertas](alerts.md)). Encaminhe-os para o seu Alertmanager e use os limites de gasto do provedor ou um gateway para recusar chamadas.

## Devemos usar contagens de tokens para ranquear equipes? { #should-we-use-token-counts-to-rank-teams }

Não recomendamos. O agente foi feito para alocação de custos: qual namespace, carga de trabalho e modelo gasta, para showback, orçamentos e para achar desperdício, como cache de prompt que não foi aproveitado. Ele marca as chamadas por Pod e carga de trabalho, não por pessoa, e o volume de tokens diz pouco sobre o valor do trabalho: um ranking por tokens premia quem gasta mais.

## Do que ele precisa nos nós? { #what-does-it-need-on-the-nodes }

Linux 5.10 ou posterior, ou um kernel RHEL 8.10, 9.6 ou 9.7, com BTF, em x86-64 ou arm64. O agente não é um contêiner privilegiado, mas alcança o nó inteiro: ele compartilha o namespace de PID do host (`hostPID`) e adiciona `BPF`, `PERFMON`, `SYS_ADMIN`, `SYS_PTRACE` e `DAC_READ_SEARCH` (e `NET_ADMIN` e `SYS_RESOURCE` em kernels antigos), com as quais pode ler a memória de qualquer processo e qualquer arquivo do nó. Cada uma é explicada em [Instalação](install.md#permissions-and-resources) e na [revisão de segurança](security-review.md#2-privileges). Ele roda só em nós Linux, e não onde DaemonSets com essas configurações são recusados, como EKS Fargate e GKE Autopilot.

## Funciona sem Kubernetes? { #does-it-work-without-kubernetes }

Sim, como um binário em um host Linux, compilado sem a feature `k8s`; nesse caso as métricas não têm rótulos de namespace, Pod ou carga de trabalho. Veja [Executar sem Kubernetes](run-binary.md).

## Onde relato um bug ou peço suporte a um provedor? { #where-do-i-report-a-bug-or-ask-for-a-provider }

Nas [GitHub Issues](https://github.com/honeybee-studio/honeybeepf-llm/issues).
