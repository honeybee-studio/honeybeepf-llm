<!-- translated from docs/en/faq.md, git blob a8f18dd83a6c -->

# Preguntas frecuentes { #faq }

!!! note ""
    Esta página es una traducción del original en inglés. Si difieren, el [original en inglés](https://honeybee-studio.github.io/honeybeepf-llm/faq/) es el correcto.

## ¿Hay que modificar las aplicaciones? { #do-i-have-to-change-my-apps }

No. Las aplicaciones siguen llamando directamente al proveedor con sus propios SDK y claves. No hay URL base que cambiar, ni biblioteca que importar, ni nada que volver a desplegar. Consulte [Cómo funciona](how-it-works.md).

## ¿Se sitúa en la ruta de la petición o ralentiza las llamadas? { #does-it-sit-in-the-request-path-or-slow-my-calls-down }

No. El agente lee copias de los búferes TLS en el nodo; las peticiones van al proveedor exactamente igual que antes, y nada espera al agente. Las sondas TLS se ejecutan en el hilo que hace la llamada en cada lectura y escritura TLS, y pequeños hooks se ejecutan en cada apertura de archivo, inicio y salida de proceso del nodo; ambos añaden un poco de CPU y de latencia ahí. Ese costo, la CPU y la memoria del propio agente, y el efecto sobre el rendimiento bajo carga se miden en el [benchmark de sobrecarga](benchmark.md); los kernels en los que funciona están en [¿Qué necesita en los nodos?](#what-does-it-need-on-the-nodes)

## ¿Lee mis prompts y claves de API? { #does-it-read-my-prompts-and-api-keys }

Las sondas copian los bytes descifrados de cada llamada a la memoria del agente en el nodo, como tiene que hacerlo cualquier herramienta que lea tráfico TLS. El agente los analiza en busca de los campos de uso y los descarta: los prompts, las respuestas, las claves de API y los encabezados distintos del nombre de host nunca se exportan ni se registran. La [revisión de seguridad](security-review.md#3-data-handling) indica qué se exporta y qué se registra, campo por campo.

## ¿Es un riesgo un agente que lee texto plano en cada nodo? { #is-an-agent-that-reads-plaintext-on-every-node-a-risk }

Es una decisión de confianza, como con cualquier agente de monitorización o de seguridad a nivel de nodo: con sus privilegios podría leer la memoria de cualquier proceso de su nodo. Lo que hace con ellos es limitado: solo exporta métricas, no registra ningún cuerpo, ninguna clave ni más encabezado que el nombre de host, y no abre ningún puerto de escucha. Sus imágenes y charts (desde 0.3.1) y sus binarios de versión (desde 0.4.0) se firman con cosign sin claves (keyless), y las imágenes llevan un SBOM y la procedencia de su compilación, así que puede comprobar lo que ejecuta ([Verificar](verify.md)). La [revisión de seguridad](security-review.md) enumera cada hook, cada privilegio y cada limitación conocida.

## ¿Qué precisión tienen los números? { #how-accurate-are-the-numbers }

Los recuentos de tokens son los del propio proveedor: el agente lee los campos de uso de cada respuesta, incluidos los tokens de caché y de razonamiento, y cada cambio en el agente se comprueba contra respuestas grabadas de proveedores ([Comprobación de precisión](accuracy.md)). El costo es una estimación: esos tokens multiplicados por una tabla de precios fechada, que se puede complementar con sus precios de contrato ([Costo y precios](cost.md)). Sin sus precios es el precio de lista antes de créditos y descuentos, así que no es el importe de su factura: [Comparar con la factura](cost.md#comparing-with-your-bill) indica con qué compararlo, y la comprobación con datos de facturación reales sigue pendiente ([#94](https://github.com/honeybee-studio/honeybeepf-llm/issues/94)). Las llamadas que el agente vio pero no pudo leer se cuentan, con un motivo, en lugar de descartarse en silencio.

## ¿Qué proveedores, lenguajes y protocolos cubre? { #which-providers-languages-and-protocols-does-it-cover }

OpenAI, Anthropic, Gemini, Bedrock, Azure OpenAI, Vertex AI, Meta y muchas API compatibles con OpenAI, desde Python, Node.js, Go, curl y cualquier otro programa que use OpenSSL o GnuTLS, por HTTP/1.1 y HTTP/2 con streaming, y OpenAI Realtime, Responses y Gemini Live por WebSocket. Todavía no: Java, NSS, Go anterior a 1.20, otras API de WebSocket ni HTTP/3; rustls y un BoringSSL o aws-lc integrado en el programa (Claude Code, Codex) solo con las [sondas experimentales de TLS integrado](guides/built-in-tls.md). La matriz completa está en [Qué se admite](providers.md), y [una métrica](guides/coverage.md) enumera las cargas de trabajo de su clúster que no se ven.

## ¿Qué no ve? { #what-does-it-not-see }

Nada que no se ejecute en un nodo con el agente: las llamadas hechas con la misma clave desde portátiles, desde runners de CI fuera del clúster o desde otros clústeres, y los agentes de programación alojados que se ejecutan en los servidores de quien los ofrece. Una sesión de Claude Managed Agents ejecuta sus llamadas al modelo en el lado de Anthropic; el agente registra cuánto crecieron los totales acumulados de la sesión, solo cuando llegan a un Pod del nodo, en la respuesta que crea la sesión y en su flujo de eventos ([Sesiones de Managed Agents](metrics.md#managed-agents-sessions)). Dentro del nodo, no se ven los programas que usan una pila TLS que aún no se sondea (vea la respuesta anterior), y [una métrica](guides/coverage.md) señala las cargas de trabajo que pueden estar entre ellos.

## Ya usamos un gateway de LLM como LiteLLM. ¿Necesitamos esto? { #we-already-run-an-llm-gateway-such-as-litellm-do-we-need-this }

Para lo que ocurre en la ruta de la llamada, un gateway es la mejor herramienta: rechazar llamadas que superan un presupuesto, enrutar y conmutar por error, cachear y guardar las claves del proveedor para que las aplicaciones nunca las vean. El agente solo registra, fuera de la ruta de la llamada, así que no puede detener una llamada; también ve las llamadas que esquivan el gateway, como las llamadas directas con el SDK y agentes de programación como Claude Code con las [sondas experimentales de TLS integrado](guides/built-in-tls.md), y etiqueta cada una con el Pod que la hizo, sin cambios en las aplicaciones. Ambos funcionan juntos: registre un gateway del clúster como [proveedor](guides/custom-providers.md) con `gateway: true` (y `plaintext` si las aplicaciones lo llaman por HTTP plano), y la llamada de la aplicación al gateway se registra bajo el Pod de la aplicación con `hop="gateway"`, que los totales del panel excluyen para que cada llamada cuente una sola vez ([Llamadas a través de un gateway](cost.md#calls-through-a-gateway)).

## ¿Por qué no usar los paneles de uso de los proveedores? { #why-not-use-the-providers-usage-dashboards }

Reparten el gasto por proyecto, espacio de trabajo, clave de API o usuario: la identidad que hizo la llamada, no la carga de trabajo; repartirlo ahí por carga de trabajo exige una clave o un proyecto por carga de trabajo, o etiquetas en cada llamada. Cuando varios servicios comparten una clave, o los agentes de CI se ejecutan con una sola cuenta de servicio, no pueden decir qué espacio de nombres o Pod lo gastó. El agente etiqueta cada llamada con su espacio de nombres, su Pod y la carga de trabajo propietaria; los datos del propio proveedor siguen siendo la factura con la que contrastar.

## ¿Puede frenar un gasto descontrolado? { #can-it-stop-runaway-spend }

Por sí solo, no: no está en la ruta de la llamada, así que registra una llamada pero no puede rechazarla. El chart incluye reglas de alerta de Prometheus sobre un presupuesto diario en USD por espacio de nombres que usted fija: `LLMSpendPaceOverBudget` se dispara cuando, al ritmo de la última hora, se superaría en un día, `LLMSpendOverBudget` cuando las últimas 24 horas lo superaron, y `LLMSpendSpike` cuando una hora cuesta varias veces lo que la misma hora de ayer ([Alertas](alerts.md)). Envíelas a su Alertmanager y use los límites de gasto del proveedor o un gateway para rechazar llamadas.

## ¿Conviene usar los recuentos de tokens para clasificar equipos? { #should-we-use-token-counts-to-rank-teams }

No lo recomendamos. El agente está hecho para repartir costos: qué espacio de nombres, carga de trabajo y modelo gasta, para showback, presupuestos y para encontrar desperdicio, como la caché de prompts que no se aprovecha. Etiqueta las llamadas por Pod y carga de trabajo, no por persona, y el volumen de tokens dice poco del valor del trabajo: una clasificación por tokens premia gastar más.

## ¿Qué necesita en los nodos? { #what-does-it-need-on-the-nodes }

Linux 5.10 o posterior, o un kernel de RHEL 8.10, 9.6 o 9.7, con BTF, en x86-64 o arm64. El agente no es un contenedor privilegiado, pero alcanza todo el nodo: comparte el espacio de nombres de PID del host (`hostPID`) y añade `BPF`, `PERFMON`, `SYS_ADMIN`, `SYS_PTRACE` y `DAC_READ_SEARCH` (y `NET_ADMIN` y `SYS_RESOURCE` en kernels antiguos), con las que puede leer la memoria de cualquier proceso y cualquier archivo del nodo. Cada una se explica en [Instalación](install.md#permissions-and-resources) y en la [revisión de seguridad](security-review.md#2-privileges). Solo se ejecuta en nodos Linux, y no donde se rechazan los DaemonSets con estos ajustes, como EKS Fargate y GKE Autopilot.

## ¿Funciona sin Kubernetes? { #does-it-work-without-kubernetes }

Sí, como binario en un host Linux, compilado sin la feature `k8s`; las métricas no llevan entonces etiquetas de espacio de nombres, Pod ni carga de trabajo. Consulte [Ejecutar sin Kubernetes](run-binary.md).

## ¿Dónde puedo reportar un error o pedir un proveedor? { #where-do-i-report-a-bug-or-ask-for-a-provider }

En [GitHub Issues](https://github.com/honeybee-studio/honeybeepf-llm/issues).
