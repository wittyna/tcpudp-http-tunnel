# tcpudp-http-tunnel

[简体中文](README.md) · [English](README.en.md) · [日本語](README.ja.md) · **Español**

**Reenvía servicios TCP / UDP a través de túneles HTTP.**

Escrito en Rust. Un único ejecutable permite ejecutar varias instancias de cliente y servidor en un solo proceso. Ambos extremos pueden escuchar en puertos locales y acceder a los servicios del otro extremo.

[**Descargar**](https://github.com/wittyna/tcpudp-http-tunnel/releases/latest): Linux amd64 / arm64 · macOS arm64 · Windows amd64. Todos los paquetes sirven como cliente, servidor o ambos a la vez.

<p align="center">
  <a href="docs/assets/tunnel-overview.es.svg">
    <img src="docs/assets/tunnel-overview.es.svg" width="100%" alt="Reenvío bidireccional: el cliente abre el túnel y ambos extremos acceden a servicios TCP/UDP del otro extremo mediante WebSocket, WebTransport, HTTP/2 o HTTP/1.1.">
  </a>
</p>

| Función | Compatibilidad |
| --- | --- |
| Reenvío bidireccional | Varios puertos TCP / UDP; TCP con dúplex completo y cierre parcial; conserva los límites de datagrama y las respuestas UDP |
| Selección automática del protocolo | **WS / WSS** → WebTransport (HTTPS) → HTTP/2 → HTTP/1.1 |
| Proxies y autenticación | HTTPS, claves compartidas, Nginx / Ingress y reescritura de rutas a través de varios proxies |
| Un solo proceso | Configuración YAML, varios roles, latidos de mantenimiento, reconexión y recarga manual |

## Inicio rápido

**1. Descarga, extrae y genera una clave**

Elige el archivo de tu plataforma en [Releases](https://github.com/wittyna/tcpudp-http-tunnel/releases/latest). Cada archivo comprimido contiene únicamente `tcpudp-http-tunnel` (`.exe` en Windows). No necesitas instalar Rust. Crea tu propio archivo de configuración; los ejemplos están en este repositorio.

Ejecuta los siguientes comandos desde el directorio de extracción en **Linux / macOS**. En Windows, despliega los comandos de PowerShell de cada paso.

```sh
(umask 077; ./tcpudp-http-tunnel --generate-key > tunnel.key)
```

<details>
<summary>Windows (PowerShell)</summary>

```powershell
.\tcpudp-http-tunnel.exe --generate-key | Set-Content -Encoding ascii .\tunnel.key
```

</details>

**2. Crea `config.yml`**

Este ejemplo local inicia dos instancias en un proceso y reenvía `127.0.0.1:10022` a un servicio SSH existente en `127.0.0.1:22` de la misma máquina:

```yaml
instances:
  server:
    mode: server
    listen: "127.0.0.1:8080"
    auth_key_file: tunnel.key
    targets:
      ssh:
        address: "127.0.0.1:22"

  client:
    mode: client
    server: "http://127.0.0.1:8080/tunnel"
    auth_key_file: tunnel.key
    forwards:
      - listen: "127.0.0.1:10022"
        target: ssh
```

**3. Comprueba la configuración e inicia el programa**

```sh
./tcpudp-http-tunnel --config config.yml --check
./tcpudp-http-tunnel --config config.yml
```

<details>
<summary>Windows (PowerShell)</summary>

```powershell
.\tcpudp-http-tunnel.exe --config config.yml --check
.\tcpudp-http-tunnel.exe --config config.yml
```

</details>

Cuando el registro muestre `authenticated ... routes ready`, conéctate desde otra terminal:

```sh
ssh -p 10022 your-user@127.0.0.1
```

Para usar dos máquinas, coloca cada instancia en la configuración de su máquina, utiliza la misma clave y ajusta la dirección de escucha del servidor y la URL del cliente. Usa **HTTPS** en redes públicas; Nginx puede encargarse de la terminación TLS. Ambos extremos utilizan el mismo programa.

## Configuración

- **`mode`** solo determina quién abre el túnel: `client` inicia la conexión y `server` la acepta.
- **`forwards`** escucha localmente; su `target` hace referencia a un nombre de `targets` del **otro extremo**. **`targets`** declara los servicios locales a los que puede acceder el otro extremo. Ambos roles admiten los dos campos.
- **TCP es el valor predeterminado; UDP se indica expresamente**: añade `protocol: udp` a las entradas correspondientes de `forwards` y `targets`. WebTransport puede transportar datagramas UDP nativos; los demás modos usan flujos fiables.
- **`instances` admite varias instancias** de ambos roles en un solo proceso. Cada instancia de servidor acepta un cliente activo; para varios clientes, utiliza varias instancias de servidor.
- **Elige una sola opción para la clave**: `auth_key_file` o `auth_key`. Las rutas de archivo son relativas al directorio del YAML. Ambos extremos deben utilizar la misma clave.

`tunnel_protocol` usa `auto` de forma predeterminada. Para fijar un protocolo, selecciona `websocket`, `webtransport`, `http2` o `http1`. La URL del cliente puede incluir una ruta; después de la reescritura del proxy, debe coincidir con `path` del servidor (por defecto, `/tunnel`).

Para usar **WebTransport**, configura `tunnel_protocol: webtransport` en ambos extremos, usa una URL `https://` en el cliente y configura TLS y un puerto UDP abierto en el servidor. Un proxy HTTP convencional de Nginx no puede reenviarlo directamente; consulta el [despliegue de WebTransport](deploy/WEBTRANSPORT.md). El modo predeterminado `auto` sigue dando prioridad a WebSocket. Si la prueba de WebTransport agota el tiempo, se permite el cambio de protocolo; un rechazo explícito o un error de autenticación/TLS lo detiene.

## Recargar la configuración

Después de guardar los cambios, **solicita la recarga manualmente**. En Linux / macOS:

```sh
kill -HUP <PID>
# Si está instalado como servicio de systemd:
sudo systemctl reload tcpudp-http-tunnel
```

En Windows, pulsa **Ctrl+Break** en la consola del programa para recargar o **Ctrl+C** para salir.

Si la recarga falla, el servicio conserva la configuración anterior. Si se aplica correctamente, solo se reinician las instancias modificadas y se cierran sus conexiones existentes. Los cambios de claves y certificados también requieren recarga; comprueba el resultado en los registros. Tras una interrupción de red, el cliente vuelve a conectarse, pero las aplicaciones deben restablecer sus conexiones TCP.

## Rendimiento y pruebas

**2026-12-11 · Apple M1 Max / macOS arm64 · compilación release.** En esta ronda, ambos extremos y el servicio de destino se ejecutaron en la misma máquina, con 4 hilos de trabajo por proceso de túnel. La tabla compara **tráfico TCP a través de WebTransport (HTTP/3 / QUIC, con TLS)** en tres rondas alternando ambas versiones, sin Nginx. `mixed32` significa **32 conexiones de descarga continua + 1 conexión de eco de 64 B**.

**Versiones comparadas:** la referencia es `v0.7.0` (`37fd919`) y la versión optimizada es la implementación `active16` del código fuente actual, aún sin publicar; los paquetes publicados de `v0.7.0` todavía no incluyen esta optimización. `auto` sigue dando prioridad a WS/WSS, por lo que estos resultados no representan el rendimiento del modo predeterminado.

| Escenario / métrica | Antes | Después |
| --- | ---: | ---: |
| P95 de ida y vuelta, 64 B sin carga | 0.367 ms | 0.227 ms |
| Descarga con una conexión | 920.321 Mbps | 927.850 Mbps |
| Dúplex completo con una conexión, suma de ambos sentidos | 1220.543 Mbps | 1220.543 Mbps |
| Caudal de descarga en mixed32 | 1065.913 Mbps | 1065.363 Mbps |
| P95 de ida y vuelta de mensajes pequeños en mixed32 | 100.831 ms | **6.770 ms** |
| CPU / RSS en mixed32 | 2.530 núcleos / 53744 KiB | 2.648 núcleos / 50800 KiB |

**Cómo interpretar los datos:** el P95 indica que aproximadamente el 95% de las solicitudes medidas en una ejecución tardaron como máximo ese tiempo; para resumir varias ejecuciones se toma la mediana de cada métrica. Los Mbps miden datos de aplicación. CPU y RSS suman ambos procesos; RSS es una instantánea posterior a la carga, no el máximo. Cada solicitud de eco espera su respuesta antes de enviar la siguiente: no es una prueba con una tasa fija de solicitudes. El cálculo del caudal incluye el tiempo necesario para completar los datos pendientes; las sondas pequeñas solo se inician durante la ventana nominal de carga.

<details>
<summary>TCP: establecimiento de conexiones, reposo, carga sostenida, lectores lentos y comparación de protocolos</summary>

En esta ronda de WT se hicieron 3 ejecuciones por grupo. Descarga, dúplex completo y mixed32 tuvieron una duración nominal de 5 segundos por ejecución; reposo y lector lento, 200 muestras cada uno. Por ejecución se midió 1 primera conexión de datos (en frío) y 10 conexiones posteriores (en caliente). La sesión de control ya estaba establecida. El tiempo de disponibilidad corresponde a una conexión de aplicación utilizable, no al arranque del proceso.

| Escenario de WT en esta ronda | Antes | Después |
| --- | ---: | ---: |
| Tiempo de la primera conexión de datos, en frío | 2.271 ms | 1.730 ms |
| Tiempo de conexiones posteriores, en caliente, P50 / P95 | 1.751 / 1.989 ms | 1.669 / 1.815 ms |
| RTT P95 de 16 KiB sin carga | 0.692 ms | 0.615 ms |
| RTT P95 de mensajes pequeños cuando otra conexión deja de leer | 0.294 ms | 0.338 ms |
| RTT P50 / P99 en mixed32 | 24.285 / 180.998 ms | 3.657 / 8.494 ms |

La mediana del P95 de mixed32 bajó un **93.3%**, con un aumento de CPU del **4.7%**. Las medianas de caudal fueron similares, pero en la tercera ronda el caudal bajó un **7.6%**; con un lector lento, el P95 aumentó 0.044 ms y, en la descarga con una conexión, RSS aumentó un 4.1%. Todas las rondas y los datos de recursos están en el [informe de esta ronda](docs/WEBTRANSPORT-FAIRNESS.md) y los [resultados originales](benchmarks/results/webtransport-fairness-20261211/README.md).

**La comparación de protocolos procede de una tanda anterior del mismo día, realizada en el árbol de trabajo de desarrollo previo a la publicación de v0.7.0; no es una comparación uniforme de los paquetes publicados. Todas las mediciones incluyen TLS y conexión directa por loopback, y no incluyen la optimización de planificación de esta ronda.** Se hicieron 3 ejecuciones por grupo, con una carga sostenida nominal de 2 segundos por ejecución y 80 muestras tanto en reposo como con un lector lento. WSS y HTTP/2 no se volvieron a medir con los cambios de WT de esta ronda; estas cifras no deben combinarse con la tabla anterior para formar una clasificación de una misma ronda.

| Escenario de tráfico TCP | WebTransport | WSS | HTTP/2 + TLS |
| --- | ---: | ---: | ---: |
| RTT P95 de 64 B sin carga, ms | 0.362 | 0.336 | 0.315 |
| RTT P95 de 16 KiB sin carga, ms | 0.566 | 0.167 | 0.272 |
| Subida con una conexión, Mbps | 1066.838 | 12291.230 | 14199.074 |
| Descarga con una conexión, Mbps | 999.378 | 11898.140 | 11914.165 |
| Dúplex completo con una conexión, suma de ambos sentidos, Mbps | 1284.461 | 12512.115 | 12940.125 |
| Descarga con 32 conexiones, Mbps | 1145.086 | 10392.983 | 10559.301 |
| Descarga en mixed32, Mbps | 1130.324 | 10149.466 | 10447.282 |
| RTT P95 en mixed32, ms | 99.678 | 219.111 | 11.437 |
| CPU en mixed32, núcleos | 2.474 | 2.227 | 3.889 |
| RSS en mixed32, MiB | 52.19 | 55.55 | 100.95 |
| RTT P95 de mensajes pequeños con un lector lento, ms | 0.625 | 0.658 | 0.490 |

En esta máquina, el caudal de WT con grandes volúmenes de datos fue claramente inferior al de WSS / HTTP/2; esto no establece un límite de ancho de banda universal del protocolo. Los CSV originales, los tamaños de muestra y los comandos de reproducción están en el [informe comparativo de protocolos](docs/WEBTRANSPORT-PERFORMANCE.md).

</details>

<details>
<summary>Alta concurrencia, reenvío inverso, límite de ancho de banda, latencia elevada y pérdida aleatoria</summary>

Todos los resultados siguientes corresponden a **TCP sobre WT**, con **1 sola ejecución** por escenario y versión en esta ronda. `mixedN` significa N descargas más 1 conexión de eco de 64 B. En el reenvío inverso, las conexiones de aplicación entran por el puerto de escucha del servidor y acceden a un destino del cliente. Los escenarios de 128 conexiones y ancho de banda limitado tuvieron una duración nominal de 3 segundos; el inverso, de 5 segundos.

| Escenario | Caudal Mbps: antes → después | RTT P95 de mensajes pequeños, ms: antes → después |
| --- | ---: | ---: |
| mixed128 | 938.334 → 922.992 | 282.555 → 45.288 |
| mixed32 inverso | 970.506 → 966.625 | 108.679 → 7.329 |
| +200 ms de RTT / 100 Mbps simulados, descarga con una conexión | 52.162 → 49.832 | — |
| Mismo modelo de limitación, mixed8 | 90.478 → 89.943 | 680.101 → 575.910 |

El caudal bajó en los cuatro escenarios. Las muestras de mensajes pequeños fueron 24 → 170 en mixed128, solo 8 → 9 en mixed8 limitado y 141 → 1156 en mixed32 inverso; un P95 con pocas muestras es solo orientativo. La transmisión real, incluida la finalización de los datos pendientes, duró 7.359 → 6.412 segundos en mixed8 limitado. Consulta el [informe de esta ronda](docs/WEBTRANSPORT-FAIRNESS.md).

En la tanda anterior también se midieron **128 conexiones dedicadas exclusivamente a descarga**, con 3 ejecuciones y una carga nominal de 2 segundos. La mediana del caudal fue de **1073.857 Mbps** y la del tiempo real de transmisión, incluida la finalización de los datos pendientes, de **5.297 segundos**. Este escenario no tiene una medición de contraste con la optimización de esta ronda.

**Las mediciones de pérdida aleatoria pertenecen a la tanda anterior y no se repitieron en esta ronda.** Un relé UDP en espacio de usuario simuló +40 ms de RTT / 100 Mbps / 1% de pérdida aleatoria en cada sentido para WT. Se hizo 1 ejecución por grupo, con una carga nominal de 1.5 segundos:

| Escenario de TCP sobre WT | Descarga Mbps | Tiempo real de transmisión y finalización de datos pendientes | RTT P95 de mensajes pequeños |
| --- | ---: | ---: | ---: |
| Descarga con una conexión | 2.962 | 12.568 s | — |
| mixed4 | 2.941 | 36.897 s | 1157.092 ms, solo 4 muestras |

Estas simulaciones no son una WAN real. Las colas y los sockets locales también pueden perder paquetes: el 1% configurado no es la tasa efectiva final de pérdida. No se ha demostrado que la optimización resuelva los problemas de redes con pérdidas. Los datos completos están en el [informe de enlaces degradados](docs/WEBTRANSPORT-PERFORMANCE.md).

</details>

<details>
<summary>UDP: comparación de protocolos, datagramas grandes, ritmo de envío y pérdidas</summary>

Aquí, **UDP es el protocolo de aplicación antes del reenvío**. WT utiliza QUIC Datagram para los datagramas que caben en el tamaño negociado y recurre a un flujo fiable para los que lo superan; WSS / HTTP/2 los transportan por flujos fiables. La fiabilidad dentro del túnel no garantiza que UDP no pierda paquetes de extremo a extremo.

**Matriz anterior del mismo día, obtenida en el árbol de desarrollo previo a la publicación de v0.7.0, no mediante una comparación uniforme de paquetes publicados:** 8 orígenes, 3 segundos de carga, 3 ejecuciones por grupo, hasta 16 paquetes por lote y 350 ms adicionales de recepción. Los pps son la tasa de envío total de todos los orígenes. El caudal solo cuenta las respuestas dentro de la ventana de carga; la tasa de paquetes faltantes también considera la ventana adicional de recepción, y el RTT incluye las respuestas recibidas en esa ventana. No hubo paquetes duplicados en ninguna ejecución.

| Escenario | Datagrama B / pps | Caudal de respuesta Mbps | Paquetes faltantes | RTT P95 bajo carga, ms |
| --- | ---: | ---: | ---: | ---: |
| UDP directo | 1024 / 20000 | 163.927 | 0% | 2.538 |
| WT | 1024 / 20000 | 163.870 | 0% | 4.399 |
| WSS | 1024 / 20000 | 163.668 | 0% | 4.690 |
| HTTP/2 + TLS | 1024 / 20000 | 163.630 | 0% | 4.591 |
| WT inverso | 1024 / 20000 | 163.753 | 0% | 4.200 |
| WT, datagramas grandes por flujo fiable | 8192 / 1000 | 63.657 | 5.143% | 24.511 |
| WT, +40 ms de RTT / 100 Mbps / 1% de pérdida aleatoria en cada sentido | 1024 / 2000 | 2.021 | 85.721% | 783.074 |

**Repetición con envío de un paquete por lote:** se mantuvieron los 8 orígenes y los 3 segundos de carga, cambiando a 1 paquete por lote y 2 segundos adicionales de recepción, con 2 ejecuciones por grupo. Como cambiaron dos condiciones a la vez, la mejora no puede atribuirse únicamente al envío de uno en uno.

| Escenario | Datagrama B / pps | Caudal de respuesta Mbps | Paquetes faltantes | RTT P95 bajo carga, ms |
| --- | ---: | ---: | ---: | ---: |
| UDP directo | 8192 / 1000 | 65.536 | 0% | 0.943 |
| WT, datagramas grandes por flujo fiable | 8192 / 1000 | 65.536 | 0% | 3.911 |
| WT, mismo modelo de pérdida | 1024 / 200 | 1.576 | 2.500% | 141.527 |
| WT, mismo modelo de pérdida | 1024 / 2000 | 2.145 | 78.725% | 1938.416 |

Con tasas de envío altas siguen apareciendo colas importantes y pérdidas graves. Estas mediciones son anteriores a la optimización; consulta el [informe UDP y los registros originales](docs/WEBTRANSPORT-PERFORMANCE.md).

**Comprobaciones adicionales de esta ronda:** en una única ejecución con 1024 B / 20000 pps, los paquetes faltantes pasaron del 2.576% al 0%. En otra ejecución con 8192 B / 1000 pps, ambas versiones recibieron todos los paquetes, pero el P95 pasó de 2.815 a 31.824 ms. Después se repitió el caso de datagramas grandes en tres rondas alternando ambas versiones: 3 segundos por ejecución, 8 orígenes, 1 paquete por lote y 2 segundos adicionales de recepción.

| 8192 B / 1000 pps, WT local | Antes | Después |
| --- | ---: | ---: |
| RTT P95 de las tres ejecuciones, ms | 6.489 / 74.468 / 1.846 | 7.710 / 2.145 / 2.349 |
| Mediana del RTT P95, ms | 6.489 | 2.349 |
| Caudal de respuesta, en cada ejecución | 65.536 Mbps | 65.536 Mbps |
| Total recibido / enviado en las tres rondas | 9000 / 9000 | 9000 / 9000 |

No hubo duplicados en ninguna de las seis ejecuciones. Las repeticiones no mostraron una regresión consistente, pero tampoco permiten prometer una mejora estable de la latencia UDP. Tanto la anomalía inicial como todas las repeticiones se conservan en el [informe de esta ronda](docs/WEBTRANSPORT-FAIRNESS.md).

</details>

<details>
<summary>HTTP/1.1 y varias capas de Nginx: mediciones anteriores, no repetidas en esta ronda</summary>

Son **mediciones independientes de versiones antiguas**. Solo muestran escenarios de despliegue que se han probado y no sirven para clasificar el rendimiento de la versión actual. Todas se realizaron en Apple M1 Max / macOS, tomando la mediana de 3 ejecuciones por grupo; cada una de las dos capas reales de Nginx utilizó 1 worker. Los 40 ms / 1 Gbps corresponden a un modelo de regulación de tráfico en espacio de usuario, que no simula el control de congestión TCP real ni pérdidas.

| Versión / fecha de la medición | Canal y ruta del tráfico TCP | Subida Mbps | Descarga Mbps | RTT P95 de 64 B sin carga, ms |
| --- | --- | ---: | ---: | ---: |
| v0.2 / 12-04 | HTTP/1.1, directo | 13627.45 | 7998.05 | 0.40 |
| v0.2 / 12-04 | HTTP/1.1 + TLS, directo | 9436.16 | 10981.20 | 0.41 |
| v0.2 / 12-04 | HTTP/1.1, dos capas de Nginx | 6268.89 | 4620.11 | 0.48 |
| v0.2 / 12-04 | HTTP/1.1 + TLS, dos capas de Nginx | 6119.60 | 4900.61 | 0.47 |
| v0.2 / 12-04 | HTTP/1.1 + TLS, dos capas de Nginx + 40 ms / 1 Gbps | 971.00 | 973.11 | 52.50 |
| v0.3.0 / 12-07 | WSS, dos capas de Nginx | 7976.83 | 7862.84 | 0.42 |
| v0.3.0 / 12-07 | HTTP/2 + TLS, dos capas de Nginx | 8631.30 | 6739.19 | 0.41 |
| v0.3.0 / 12-07 | WSS, dos capas de Nginx + 40 ms / 1 Gbps | 972.15 | 974.13 | 50.70 |
| v0.3.0 / 12-07 | HTTP/2 + TLS, dos capas de Nginx + 40 ms / 1 Gbps | 971.30 | 970.09 | 52.43 |

Todas las fechas corresponden a 2026. El protocolo de entrada y el del upstream de Nginx son distintos: WSS utiliza HTTP/1.1 Upgrade, mientras que la entrada HTTP/2 se convierte en HTTP/1.1 hacia el upstream. Estos proxies HTTP convencionales no se probaron con WT. Las duraciones completas, las latencias bajo carga, el reenvío inverso y los datos originales están en el [informe HTTP/1.1 / HTTP/2](benchmarks/UNIFIED_REPORT.md) y el [informe de proxy WSS / HTTP/2](benchmarks/WS_REPORT.md).

</details>

<details>
<summary>Regresión funcional, cobertura de proxies y límites de las pruebas</summary>

La regresión local en modo release tras esta optimización terminó con **148 pruebas superadas, 0 fallidas y 3 omitidas**. También pasaron Clippy, tratando las advertencias como errores, la comprobación de formato y la compilación release. [Registro completo](benchmarks/results/webtransport-fairness-20261211/validation-1.log) / [Comandos ejecutados](benchmarks/results/webtransport-fairness-20261211/validation-commands.json).

| Escenario | Resultado de la validación |
| --- | --- |
| WS/WSS, HTTP/HTTPS × HTTP/1.1 / HTTP/2, WT | Superadas las pruebas de TCP bidireccional, concurrencia, varios puertos, transferencia binaria y cierre parcial |
| UDP / TCP mixtos | Superadas las pruebas de límites de datagrama, varios orígenes, reenvío inverso, rechazo de protocolos incompatibles y reconexión |
| Configuración y autenticación | Superadas la validación YAML, la rotación de claves y certificados y la conservación del servicio anterior ante una configuración incorrecta |
| Recarga manual | Guardar no aplica cambios automáticamente; tras SIGHUP solo se reinician las instancias modificadas y se conservan las conexiones de las demás |
| Planificación de escrituras WT | Superadas las pruebas de reintento tras cancelación sin pérdida ni duplicación de bytes y de progreso simultáneo de flujos grandes y pequeños con un solo hilo |
| Nginx real: reescritura de rutas, inactividad y reinicio; UDP con dos capas de proxy | Las 3 pruebas se omitieron en esta ronda y no se dan por superadas; las validaciones anteriores figuran en los informes siguientes |

Las pruebas anteriores de Nginx cubren dos capas de reescritura de rutas, **2 segundos de tiempo de espera del proxy / latidos cada 1 segundo / 7 segundos de inactividad de la aplicación**, respuesta tardía tras un cierre parcial y recuperación de conexiones nuevas después de reiniciar el proxy; consulta la [validación de proxies](benchmarks/WS_REPORT.md). El entorno de despliegue local de `/helloworld` superó 6 escenarios de selección automática con alternativas y modos forzados de WSS, H2 y H1; consulta la [validación del punto de entrada](benchmarks/RELEASE_0.6.1.md). Esto no significa que se haya accedido a la dirección de producción.

En esta ronda no se midió el rendimiento en Linux / Windows, una WAN real, Kubernetes Ingress, el punto de entrada de producción, la estabilidad a largo plazo ni decenas de miles de conexiones simultáneas. Tampoco se repitieron la matriz de rendimiento con pérdida aleatoria ni la validación de los paquetes para todas las plataformas. Estas cifras de rendimiento no constituyen un SLA de producción.

</details>

## Más documentación

Las guías detalladas y los comentarios de los ejemplos siguientes están actualmente en **chino simplificado**.

| Tarea | Guía / ejemplo |
| --- | --- |
| Configurar cada extremo | [Servidor](config/server.yml) · [Cliente](config/client.yml) |
| Ejecutar varias instancias o ajustar parámetros | [Uso mixto](config/multi.yml) · [Configuración completa, con TLS](config/full.yml) |
| Activar WebTransport | [Despliegue y límites](deploy/WEBTRANSPORT.md) · [Servidor](config/webtransport-server.yml) · [Cliente](config/webtransport-client.yml) |
| Reenviar UDP | [Configuración y límites de UDP](deploy/UDP.md) |
| Mantener el programa en ejecución en Linux | [Despliegue y systemd](deploy/LINUX.md) |
| Ejecutar en Windows | [Inicio y recarga con PowerShell](deploy/WINDOWS-AMD64.md) |
| Consultar las mediciones | [Resumen de escenarios](#rendimiento-y-pruebas) · [Comparación de la optimización WT](docs/WEBTRANSPORT-FAIRNESS.md) · [Protocolos y enlaces degradados](docs/WEBTRANSPORT-PERFORMANCE.md) |
| Compilar desde el código fuente | [Instrucciones de compilación](docs/BUILDING.md) |
| Usar proxies inversos | [Varias capas de Nginx](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| Acceder a los puertos 22 / 3000 / 3306 mediante `/helloworld` | [Ejemplo de despliegue](deploy/nbfeyy/DEPLOY.md) |

Cada capa de Nginx debe reenviar las cabeceras Upgrade de WebSocket y desactivar el almacenamiento en búfer de solicitudes y respuestas. El tiempo de espera por inactividad del proxy debe superar el intervalo entre latidos; las plantillas usan **un latido cada 15 segundos / un tiempo de espera de 60 segundos**.
