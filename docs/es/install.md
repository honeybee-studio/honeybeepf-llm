<!-- translated from docs/en/install.md, git blob d5c2cdf15cce -->

# Instalación { #install }

!!! note ""
    Esta página es una traducción del original en inglés. Si difieren, el [original en inglés](https://honeybee-studio.github.io/honeybeepf-llm/install/) es el correcto.

El [Inicio rápido](quickstart.md) instala solo el agente y lee las llamadas de su log. Esta página lo instala con el pipeline de métricas: el agente envía métricas de OpenTelemetry a un Collector, del que Prometheus las recoge, y los [dashboards de Grafana](grafana/README.md) leen de Prometheus.

## Agente, Collector y Prometheus { #agent-collector-and-prometheus }

Requiere un clúster de Kubernetes cuyos nodos ejecuten un kernel Linux 5.10+ o RHEL 8.10 / 9.6 / 9.7, `kubectl` y Helm 3. Estos pasos instalan la última versión, v0.7.0, con un Prometheus y un OpenTelemetry Collector incluidos. Cada versión publica los tres charts en `oci://ghcr.io/honeybee-studio/charts` con su propio número de versión, así que use el mismo `--version` en todos.

GKE Autopilot y EKS Fargate no son compatibles: Autopilot bloquea el acceso al host que el agente necesita y Fargate no ejecuta DaemonSets. Si su clúster aplica Pod Security, el espacio de nombres del agente necesita el nivel `privileged`. Etiquételo después de crearlo: `kubectl label namespace honeybeepf pod-security.kubernetes.io/enforce=privileged`.

```bash
kubectl create namespace honeybeepf
helm install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317
```

Para ver las llamadas al LLM a medida que ocurren:

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix -f --tail=-1 --max-log-requests=50 | grep -E 'LLM [A-Z]|attach_failed'
```

El comando sigue al agente en todos los nodos, hasta 50 (aumente `--max-log-requests` si tiene más). El [Inicio rápido](quickstart.md#2-watch-the-calls) explica qué significa cada tipo de línea.

```
[pod/honeybeepf-llm-9xpjt/honeybeepf-llm] 2026-12-31T09:09:35.286973Z  INFO honeybeepf_llm::probes::builtin::llm::processor::background: LLM SUCCESS | PID: 23326 | Model: claude-sonnet-4-5 | Transport: tls | Latency: 0.01s | Tokens: 1900 (Prompt: 1500, Compl: 400, Cache read: 0, Cache write: 0) | Pod: team-b/support-bot-5cc7dbd5d8-gl8nx | List cost: $0.0105
```

El Prometheus incluido es el Service `honeybeepf-llm-prometheus-server` (puerto 80) en el espacio de nombres `honeybeepf`; la [referencia de métricas](metrics.md) tiene consultas de ejemplo, y [Dashboards de Grafana](grafana/README.md) explica cómo cargar el dashboard de costos.

Carga las [reglas de alerta](alerts.md) desde el ConfigMap `honeybeepf-llm-alert-rules` del chart del agente, así que los presupuestos y los demás valores `alerts.*` fijados en el chart del agente llegan a él, pero solo mientras ambos charts estén en el mismo espacio de nombres (charts posteriores a 0.6.0).

### Ver el costo por espacio de nombres { #see-the-cost-per-namespace }

Unos 3 minutos después de las primeras llamadas (cada serie nueva [empieza en 0](metrics.md#a-new-series-starts-at-0) durante 90 segundos, el agente exporta cada 30 segundos y Prometheus recopila cada minuto), consulte al Prometheus incluido el costo estimado en USD por espacio de nombres que llama durante la última hora. Redirija su puerto y deje este comando en ejecución:

```bash
kubectl -n honeybeepf port-forward svc/honeybeepf-llm-prometheus-server 9090:80
```

Cuando muestre `Forwarding from`, ejecute la consulta en una segunda terminal (usa `jq`):

```bash
curl -sS localhost:9090/api/v1/query --data-urlencode \
  'query=sum by (target_namespace) (increase(honeybeepf_llm_cost_usd_total[1h]))' \
  | jq -r '.data.result[] | "\(.metric.target_namespace)\t$\(.value[1])"'
```

Cada línea es un espacio de nombres y su gasto en USD a los precios de lista de la [tabla de precios](cost.md), por ejemplo:

```
team-b  $0.7763023104070405
team-a  $0.3274003639177544
team-c  $0.06609820396581687
```

Si no aparece nada, ninguna llamada con precio ha llegado aún a Prometheus; vuelva a intentarlo en un minuto. Las llamadas a modelos sin precio se cuentan en su lugar en `honeybeepf_llm_unpriced_tokens_total`.

### Cuánto tiempo guarda los datos el Prometheus incluido { #how-long-the-bundled-prometheus-keeps-data }

El Prometheus incluido guarda 35 días de métricas, como máximo 7 GB, en un volumen de 8Gi de la StorageClass predeterminada del clúster, así que un mes natural de gasto sobrevive a un reinicio de Prometheus. Con su recolección cada minuto, una serie ocupa unos 100 KB en 35 días, así que 10.000 series necesitan alrededor de 1 GB; `target_pod_name` hace que el número crezca a medida que los pods van y vienen.

En un clúster sin StorageClass predeterminada, el volumen se queda en `Pending` y Prometheus no arranca. Indique una clase o, en un clúster de pruebas, guarde los datos solo hasta que el pod se reinicie. El comando sirve tanto para una primera instalación como para una cuyo volumen ya está en `Pending`:

```bash
helm upgrade --install honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf \
  --set prometheus.server.persistentVolume.storageClass=<class>
# o, los datos se pierden cuando el pod se reinicia:
#   --set prometheus.server.persistentVolume.enabled=false
```

Si falla con `spec is immutable`, el volumen se creó con otra clase. Ejecute `helm uninstall honeybeepf-llm-prometheus -n honeybeepf`, que elimina ese volumen y todos los datos que contenga, y después repita el comando.

Para guardar más de un mes, aumente juntos `prometheus.server.retention`, `prometheus.server.retentionSize` y `prometheus.server.persistentVolume.size`, o envíe las métricas a un almacenamiento a largo plazo (Thanos, Mimir, VictoriaMetrics) con `remote_write` de Prometheus.

### Actualizar el Prometheus incluido a Prometheus 3 { #upgrading-the-bundled-prometheus-to-prometheus-3 }

Los charts posteriores a 0.6.0 incluyen Prometheus 3 en lugar de Prometheus 2.48. `helm upgrade` conserva el volumen y los datos que contiene, y las reglas de alerta y los dashboards funcionan como antes. Compruebe primero lo siguiente:

- Volver al chart 0.6.0 puede provocar pérdida de datos: Prometheus 3 escribe bloques de datos que solo Prometheus 2.55 o posterior puede leer, y el chart 0.6.0 ejecuta 2.48. Haga una instantánea del volumen antes de actualizar si es posible que revierta la actualización.
- Los percentiles de latencia sobre una ventana que abarca la actualización pueden ser incorrectos, porque Prometheus 3 guarda la etiqueta de bucket del histograma `le="1"` como `le="1.0"`; vuelven a ser correctos una vez que la ventana ya no incluye la actualización.
- Sus propias consultas y reglas: en Prometheus 3, `.` en una expresión regular también coincide con un salto de línea, un rango como `[5m]` ya no incluye una muestra situada exactamente en su inicio y `holt_winters` ahora es `double_exponential_smoothing`, disponible solo con `--enable-feature=promql-experimental-functions`. Consulte la [guía de migración a Prometheus 3](https://prometheus.io/docs/prometheus/latest/migration/).
- Sus propios trabajos de recopilación: una lista en `prometheus.serverFiles."prometheus.yml".scrape_configs` ahora se añade después de los trabajos predeterminados del chart en lugar de reemplazarlos. Mueva sus trabajos al mapa `prometheus.scrapeConfigs` o establezca `prometheus.scrapeConfigs: null` para conservar solo su lista.
- Sus propias reglas de relabeling: los trabajos para los Services anotados y para el servidor de API ahora descubren los destinos mediante EndpointSlices, así que una regla de relabeling que lee etiquetas `__meta_kubernetes_endpoint_*` o `__meta_kubernetes_endpoints_*` tiene que leer las etiquetas `__meta_kubernetes_endpointslice_*` en su lugar (por ejemplo, `__meta_kubernetes_endpointslice_port_name`). La recopilación de un destino que responde sin un encabezado `Content-Type` válido ahora falla.

## Un collector fuera del clúster { #a-collector-outside-the-cluster }

Para enviar métricas a un collector fuera del clúster, use TLS y, si el collector lo requiere, un encabezado de autenticación:

```bash
kubectl -n honeybeepf create secret generic otel-ca --from-file=ca.crt=./collector-ca.crt   # only for a private CA
kubectl -n honeybeepf create secret generic otel-auth --from-literal=headers='authorization=Bearer <token>'
helm upgrade --install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values \
  --set output.otlp.endpoint=https://otel.example.com:4317 \
  --set output.otlp.caSecret=otel-ca \
  --set output.otlp.headersSecret.name=otel-auth --set output.otlp.headersSecret.key=headers
```

`--reset-then-reuse-values` (Helm 3.14 o posterior) conserva los valores que fijó antes y toma todo lo demás del chart que instala ahora, así que un chart más nuevo ejecuta su propia imagen; `--reuse-values` conservaría el digest de imagen del chart anterior.

Un endpoint `https://` se verifica con la CA de `caSecret` si está definida y, si no, con los certificados raíz del sistema; `host:port` y `http://` no se cifran.

## kube-prometheus-stack { #kube-prometheus-stack }

El Prometheus Operator recopila lo que nombra un ServiceMonitor y carga reglas desde un PrometheusRule, ambos seleccionados por la etiqueta `release` de su release de kube-prometheus-stack. Omita el Prometheus incluido y active ambos (charts posteriores a 0.6.0):

```bash
helm install honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf \
  --set opentelemetry-collector.serviceMonitor.enabled=true \
  --set opentelemetry-collector.serviceMonitor.extraLabels.release=kube-prometheus-stack
helm install honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf \
  --set output.otlp.endpoint=honeybeepf-llm-otel-collector-opentelemetry-collector:4317 \
  --set alerts.prometheusRule.enabled=true \
  --set alerts.prometheusRule.labels.release=kube-prometheus-stack
```

El ServiceMonitor recopila el puerto `prometheus` del Collector, el 8889. Para usar en su lugar un Collector que ya ejecuta, apunte `output.otlp.endpoint` a él: su exporter `prometheus` guarda los nombres de métricas del agente tal como son, siempre que el `namespace` del exporter quede sin definir.

## Permisos y recursos { #permissions-and-resources }

El agente necesita `hostPID` y las capacidades `BPF`, `PERFMON`, `SYS_ADMIN`, `SYS_PTRACE`, `DAC_READ_SEARCH`, `NET_ADMIN` y `SYS_RESOURCE`, y solicita 50m de CPU / 128Mi por nodo (límites de 1 CPU / 1Gi); consulte [`values.yaml`](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/honeybeepf-llm/values.yaml).

Dos de esas capacidades solo hacen falta en kernels antiguos. El chart las concede para que una misma instalación funcione en todos los nodos; si todos sus nodos ejecutan un kernel más reciente, puede quitarlas:

| Capacidad | Necesaria cuando un nodo ejecuta | Motivo | Se puede quitar cuando todos los nodos ejecutan |
|---|---|---|---|
| `NET_ADMIN` | un kernel anterior a 6.9 | el agente crea un mapa de sockets al iniciarse, incluso con la captura de texto plano desactivada, y esos kernels requieren `NET_ADMIN` para ello | 6.9 o posterior |
| `SYS_RESOURCE` | un kernel anterior a 5.11 | esos kernels computan la memoria de los mapas BPF dentro del límite de memlock, que el agente eleva al iniciarse | 5.11 o posterior |

Al definir la lista se reemplaza la original, así que conserve las otras cinco. Por ejemplo, si todos los nodos ejecutan 6.9 o posterior:

```yaml
securityContext:
  capabilities:
    add: [BPF, PERFMON, SYS_ADMIN, SYS_PTRACE, DAC_READ_SEARCH]
```

Si falta una capacidad que necesita el kernel del nodo, el agente se detiene al iniciarse con `Operation not permitted` cuando crea un mapa. Sin `DAC_READ_SEARCH` se inicia, pero no registra un programa que se ejecuta como usuario no root y cuyo archivo de biblioteca TLS se ha eliminado: Java con netty-tcnative, que elimina la biblioteca una vez cargada, o un programa que sigue en ejecución después de que una actualización de paquetes reemplazara su biblioteca.

## Actualización { #upgrade }

Estos pasos actualizan los tres charts instalados arriba. Se probaron desde 0.7.0; desde 0.6.0 o anterior, lea también [Actualizar el Prometheus incluido a Prometheus 3](#upgrading-the-bundled-prometheus-to-prometheus-3).

Antes de actualizar desde 0.7.0, compruebe lo siguiente:

- Los valores propios que tenga en `opentelemetry-collector.config` deben pasar a `opentelemetry-collector.alternateConfig`; de lo contrario, se ignoran sin ningún error. Consulte [Cambiar la configuración del collector (en inglés)](https://github.com/honeybee-studio/honeybeepf-llm/blob/main/charts/README.md#changing-the-collectors-configuration).
- El agente necesita una capacidad nueva, `DAC_READ_SEARCH` ([para qué sirve](#permissions-and-resources)). Añádala a la política que limite las capacidades con una lista de permitidas, si tiene una, y a su propio `securityContext.capabilities.add` si definió esa lista.
- Un espacio de nombres que aplica el nivel de Pod Security `baseline` o `restricted` necesita antes `privileged`; de lo contrario, el agente antiguo se elimina y el nuevo no puede iniciarse. Ejecute el comando de etiquetado de [arriba](#agent-collector-and-prometheus) con `--overwrite`.

Después, actualice los charts con Helm 3.14 o posterior. Omita los charts que no haya instalado:

```bash
helm upgrade honeybeepf-llm-prometheus oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-prometheus --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm-otel-collector oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm-otel-collector --version 0.7.0 -n honeybeepf --reset-then-reuse-values
helm upgrade honeybeepf-llm oci://ghcr.io/honeybee-studio/charts/honeybeepf-llm --version 0.7.0 -n honeybeepf --reset-then-reuse-values
```

`--reset-then-reuse-values` conserva los valores que usted definió y toma el resto del chart nuevo. No use `--reuse-values`: conserva el digest de imagen del chart antiguo, lo que dejaría en ejecución el agente antiguo. Los charts del agente posteriores a 0.7.0 detienen una actualización así con un error que indica la opción correcta.

Compruebe qué versión se está ejecutando:

```bash
kubectl rollout status ds/honeybeepf-llm -n honeybeepf
kubectl logs -n honeybeepf -l app.kubernetes.io/name=honeybeepf-llm --prefix --tail=-1 | grep 'honeybeepf-llm starting'
```

La primera línea de log de cada agente contiene `version=`, que debe ser la versión que instaló. `helm list` no lo indica: muestra la versión del chart, no la del agente que se está ejecutando.

Una actualización pierde algunas llamadas. Medido en un solo nodo k3s:

- Las llamadas a LLM hechas mientras se reemplaza el agente de un nodo, unos 10 segundos, no se registran. Si la descarga de la imagen es lenta, ese tiempo se alarga.
- Cuando se reemplaza el pod del collector, falta en los dashboards alrededor de un minuto de llamadas y costo: los contadores siguen avanzando, pero `increase()` no ve ese incremento.

Para volver atrás, ejecute `helm rollback honeybeepf-llm -n honeybeepf`, y lo mismo con el nombre de cada uno de los demás charts que quiera devolver a su versión anterior.

## Desinstalación { #uninstall }

```bash
helm uninstall honeybeepf-llm honeybeepf-llm-otel-collector honeybeepf-llm-prometheus -n honeybeepf
kubectl delete namespace honeybeepf
```

Antes de instalar una versión puede [verificar sus firmas](verify.md); para ejecutar una imagen compilada a partir de su propia copia del repositorio, consulte [Compilar desde el código fuente](build.md).
