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

[Inicio rápido](#inicio-rápido) · [Configuración](#configuración) · [Rendimiento](#rendimiento-y-pruebas) · [Despliegue y documentación](#más-documentación)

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

**Entorno de prueba:** 2026-12-11, Apple M1 Max / macOS arm64, compilación release y 4 hilos de trabajo en cada extremo.

**Canal probado:** WebTransport (HTTP/3 / QUIC + TLS), conexión local directa, sin Nginx. Los resultados corresponden al código optimizado, todavía no incluido en los paquetes de v0.7.0. El modo predeterminado `auto` da prioridad a WS/WSS, por lo que estas cifras no se aplican a él.

**Latencia · cuanto menor, mejor**

| Escenario de tráfico TCP | P95 de ida y vuelta (ms) |
| --- | ---: |
| Sin carga, eco de 64 B | 0.227 |
| Sin carga, eco de 16 KiB | 0.615 |
| Carga mixta de 32 descargas | **6.770** |
| Eco en una conexión independiente mientras otra deja de leer | 0.338 |

**Caudal · cuanto mayor, mejor**

| Escenario de tráfico TCP | Caudal (Mbps) |
| --- | ---: |
| Descarga con una conexión | 927.9 |
| Dúplex completo con una conexión, suma de ambos sentidos | 1220.5 |
| Carga mixta de 32 descargas, caudal de descarga total | 1065.4 |

**Uso de recursos · suma de los procesos de ambos extremos**

| Escenario de tráfico TCP | CPU (núcleos) | Memoria RSS (MiB) |
| --- | ---: | ---: |
| Carga mixta de 32 descargas | 2.65 | 49.6 |

La carga mixta de 32 descargas combina 32 conexiones de descarga continua y 1 conexión de eco de 64 B. Los valores anteriores son las medianas de cada métrica de 3 ejecuciones, con una carga sostenida nominal de 5 segundos por ejecución. El P95 indica que aproximadamente el 95% de las solicitudes medidas no supera ese tiempo; RSS es una instantánea posterior a la carga, no el máximo.

<details>
<summary>Establecimiento de conexiones TCP y metodología</summary>

La sesión de control ya estaba establecida. El tiempo de disponibilidad corresponde a una conexión de aplicación utilizable, no al arranque del proceso. Cada caso se ejecutó en 3 rondas.

| Fase de conexión | Disponibilidad P50 (ms) | Disponibilidad P95 (ms) | Muestras por ronda |
| --- | ---: | ---: | ---: |
| Primera conexión de aplicación | 1.730 | — | 1 |
| Conexiones de aplicación posteriores | 1.669 | 1.815 | 10 |

Los escenarios sin carga y con lector lento incluyeron 200 muestras por ronda cada uno. En la carga mixta de 32 descargas, el RTT P50 / P99 fue de 3.657 / 8.494 ms; los P95 de las tres rondas fueron 6.460 / 6.770 / 7.790 ms y el caudal osciló entre 974.3–1081.1 Mbps.

Cada solicitud de eco espera su respuesta antes de enviar la siguiente; no es una prueba con una tasa fija de solicitudes. El caudal se calcula con bytes de aplicación e incluye el tiempo necesario para completar los datos pendientes. Las solicitudes de eco solo se inician durante la ventana nominal de carga. Las mediciones breves presentan variaciones.

</details>

<details>
<summary>Alta concurrencia, reenvío inverso y redes limitadas</summary>

Todos los casos utilizan TCP sobre WebTransport, con 1 sola ejecución por escenario. La carga mixta combina el número indicado de descargas y 1 conexión de eco de 64 B. En el reenvío inverso, la aplicación se conecta al puerto de escucha del servidor para acceder a un destino del cliente.

| Escenario | Caudal de descarga (Mbps) | P95 de eco (ms) |
| --- | ---: | ---: |
| Carga mixta de 128 descargas | 923.0 | 45.288 |
| Carga mixta de 32 descargas inversas | 966.6 | 7.329 |
| +200 ms de RTT / 100 Mbps simulados, descarga con una conexión | 49.8 | — |
| Mismo modelo de limitación, carga mixta de 8 descargas | 89.9 | 575.910 |

La duración nominal de carga fue de 3 segundos en los escenarios de 128 descargas y red limitada, y de 5 segundos en el inverso. Los tres escenarios mixtos tuvieron 170, 1156 y 9 muestras de eco, respectivamente. En el caso limitado de 8 descargas, la transmisión real, incluida la finalización de los datos pendientes, duró 6.412 segundos. El límite de caudal y la latencia se simularon con un relé UDP local en espacio de usuario, no en una WAN real; los resultados con pocas muestras son solo orientativos.

</details>

<details>
<summary>Datagramas UDP nativos y datagramas grandes</summary>

UDP es el protocolo de aplicación antes del reenvío; el canal sigue siendo WebTransport. Cada escenario tiene 8 orígenes: los datagramas de 1024 B se envían mediante QUIC Datagram a una tasa total de 20000 paquetes/s; los de 8192 B recurren a un flujo fiable a una tasa total de 1000 paquetes/s.

| Escenario | Caudal de respuesta (Mbps) | RTT P95 (ms) | Paquetes faltantes (%) |
| --- | ---: | ---: | ---: |
| Datagramas nativos de 1024 B | 163.4 | 4.535 | 0 |
| Datagramas grandes de 8192 B, una prueba breve | 65.5 | 31.824 | 0 |
| Datagramas grandes de 8192 B, tres rondas de repetición | 65.5 | 2.349 | 0 |

Los dos primeros casos se ejecutaron 1 vez cada uno, con 2 segundos de carga; las tres repeticiones tuvieron 3 segundos de carga cada una. Con 1024 B se enviaron hasta 16 paquetes por lote, con 350 ms adicionales de recepción; con 8192 B se envió 1 paquete por lote, con 2 segundos adicionales de recepción.

El caudal solo cuenta las respuestas dentro de la ventana de carga; la tasa de paquetes faltantes y el RTT también consideran la ventana adicional de recepción. No hubo duplicados en ninguna ejecución. En las tres repeticiones con datagramas grandes se recibieron los 3000 paquetes de cada ronda, con P95 de 7.710 / 2.145 / 2.349 ms. La prueba breve llegó a 31.824 ms: la mediana de las repeticiones no garantiza una latencia estable. La fiabilidad dentro del túnel tampoco garantiza que UDP no pierda paquetes de extremo a extremo.

</details>

<details>
<summary>Validación funcional y alcance de las pruebas</summary>

**148 pruebas superadas · 0 fallidas · 3 omitidas.** Tras la optimización pasaron la regresión local en modo release, Clippy con las advertencias tratadas como errores, la comprobación de formato y la compilación release.

| Alcance de la validación | Resultado |
| --- | --- |
| WS/WSS, HTTP/HTTPS × HTTP/1.1 / HTTP/2, WebTransport | Superadas las pruebas de TCP bidireccional, concurrencia, varios puertos, transferencia binaria y cierre parcial |
| TCP / UDP mixtos | Superadas las pruebas de límites de datagrama, varios orígenes, reenvío inverso, rechazo de protocolos incompatibles y reconexión |
| Configuración, autenticación y recarga manual | Superadas las pruebas de rotación de claves y certificados, conservación del servicio anterior ante una configuración incorrecta, ausencia de recarga automática al guardar y conservación de conexiones en las instancias sin cambios |
| Planificación de escrituras WT | Superadas las pruebas de reintento tras cancelación sin pérdida ni duplicación de bytes y de progreso simultáneo de flujos grandes y pequeños con un solo hilo |
| Nginx real | 3 pruebas omitidas; los escenarios con proxy no se validaron en esta ronda |

En esta ronda, WS/WSS, HTTP/2 y HTTP/1.1 solo pasaron pruebas de regresión funcional; no se volvió a medir su rendimiento. Tampoco se midieron el rendimiento con pérdida aleatoria, el rendimiento en Linux / Windows, una WAN real, Ingress, el punto de entrada de producción ni la estabilidad a largo plazo.

[Registros originales de medición](benchmarks/results/webtransport-fairness-20261211/README.md) · [Registro de pruebas funcionales](benchmarks/results/webtransport-fairness-20261211/validation-1.log)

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
| Consultar las mediciones | [Resumen de escenarios](#rendimiento-y-pruebas) · [Registros originales](benchmarks/results/webtransport-fairness-20261211/README.md) |
| Compilar desde el código fuente | [Instrucciones de compilación](docs/BUILDING.md) |
| Usar proxies inversos | [Varias capas de Nginx](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| Acceder a los puertos 22 / 3000 / 3306 mediante `/helloworld` | [Ejemplo de despliegue](deploy/nbfeyy/DEPLOY.md) |

Cada capa de Nginx debe reenviar las cabeceras Upgrade de WebSocket y desactivar el almacenamiento en búfer de solicitudes y respuestas. El tiempo de espera por inactividad del proxy debe superar el intervalo entre latidos; las plantillas usan **un latido cada 15 segundos / un tiempo de espera de 60 segundos**.
