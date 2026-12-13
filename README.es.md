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

[Inicio rápido](#inicio-rápido) · [Configuración](#configuración) · [Comparación](#comparación) · [Rendimiento](#rendimiento-y-pruebas) · [Despliegue y documentación](#más-documentación)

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


### Proxy dinámico SOCKS5

SOCKS5 sirve cuando el destino se elige al abrir cada conexión: por ejemplo, para llegar por el túnel a SSH, bases de datos o servicios HTTP de una red privada, o para acceder a muchos destinos `host:port`. La aplicación usa un solo puerto SOCKS5 local en vez de una entrada `forwards` por cada destino.

| Configuración | Significado |
| --- | --- |
| `socks5.listen` | Abre la entrada SOCKS5 local que usan las aplicaciones. Opcional. |
| `socks5.allow` | Lista de destinos locales que el otro extremo puede alcanzar. Opcional. |

Ambos extremos deben tener una sección `socks5` para anunciar esta capacidad durante el registro de control. Un extremo puede configurar solo `listen` y el otro solo `allow`. Después de la solicitud de la aplicación, el extremo que contiene el destino abre el `host:port` final. `allow: ["*"]` permite cualquier destino y puede crear un proxy abierto; en producción usa una lista explícita.

Para una prueba local en un solo proceso, cambia la URL de `server` a `http://127.0.0.1:8080/tunnel`. En producción pública conserva HTTPS y haz que Nginx reenvíe al puerto de escucha del servidor.

**Configuración completa de los dos extremos** (también disponible en [`config/socks5.yml`](config/socks5.yml)). Al desplegar en dos máquinas, conserva en cada una la instancia correspondiente. Si un proceso administra ambos lados, conserva las dos instancias siguientes.

```yaml
instances:
  server:
    mode: server
    listen: "0.0.0.0:8080"
    path: "/tunnel"
    tunnel_protocol: auto
    auth_key_file: secrets/tunnel.key
    socks5:
      # Las aplicaciones del servidor acceden a client.allow por este puerto.
      listen: "127.0.0.1:2080"
      # El otro extremo puede acceder a estos servicios del servidor.
      allow:
        - "127.0.0.1:22"
        - "127.0.0.1:3000"
        - "127.0.0.1:3306"

  client:
    mode: client
    server: "https://tunnel.example.com/tunnel"  # Nginx termina TLS y reenvía a server:8080
    tunnel_protocol: auto
    auth_key_file: secrets/tunnel.key
    socks5:
      # Las aplicaciones del cliente usan esta entrada SOCKS5.
      listen: "127.0.0.1:1080"
      # El otro extremo puede acceder a este servicio del cliente.
      allow:
        - "127.0.0.1:9000"
```

Ejemplos:

```sh
curl --proxy socks5h://127.0.0.1:1080 http://internal.example
ssh -o 'ProxyCommand=nc -x 127.0.0.1:1080 %h %p' user@127.0.0.1
curl --proxy socks5h://127.0.0.1:2080 http://127.0.0.1:9000
```

Elegir entre `forwards` fijos y SOCKS5:

| Situación | Recomendación |
| --- | --- |
| Pocos servicios fijos como 22, 3000 y 3306 | Usa `forwards`; las reglas son explícitas y la aplicación usa puertos locales fijos. |
| Muchos destinos, destinos variables o aplicaciones que ya soportan SOCKS5 | Usa SOCKS5 y mantén la lista `allow`. |
| La aplicación no soporta SOCKS5 y solo necesita pocos servicios fijos | Usa `forwards`. |

La fila “Proxy SOCKS5” de la comparación significa esta capacidad dinámica `host:port`. No expone todos los destinos automáticamente y es diferente del reenvío de puertos fijos.

## Recargar la configuración

Después de guardar los cambios, **solicita la recarga manualmente**. En Linux / macOS:

```sh
kill -HUP <PID>
# Si está instalado como servicio de systemd:
sudo systemctl reload tcpudp-http-tunnel
```

En Windows, pulsa **Ctrl+Break** en la consola del programa para recargar o **Ctrl+C** para salir.

Si la recarga falla, el servicio conserva la configuración anterior. Si se aplica correctamente, solo se reinician las instancias modificadas y se cierran sus conexiones existentes. Los cambios de claves y certificados también requieren recarga; comprueba el resultado en los registros. Tras una interrupción de red, el cliente vuelve a conectarse, pero las aplicaciones deben restablecer sus conexiones TCP.

## Comparación

Verificado con la documentación y el código oficiales el **2026-12-11**. ✓ indica compatibilidad; — indica que no se ofrece o no está documentado. Las filas de protocolos describen el **transporte del túnel**; TCP / UDP es el tráfico de aplicación reenviado.

| Capacidad | **Este proyecto** | [Chisel](https://github.com/jpillora/chisel) | [wstunnel](https://github.com/erebe/wstunnel) | [GOST](https://gost.run/en/) | [frp](https://github.com/fatedier/frp) | [rathole](https://github.com/rathole-org/rathole) |
| --- | --- | --- | --- | --- | --- | --- |
| Reenvío TCP / UDP | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |
| Reenvío local / inverso | ✓ / ✓ | ✓ / ✓ | ✓ / ✓ | ✓ / ✓ | Inverso / visitor | Inverso |
| Transporte WS / WSS | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |
| Transporte HTTP/1.1 normal (sin WS) | ✓ | — | — | ✓ PHT | — | — |
| Transporte HTTP/2 | ✓ | — | ✓ | ✓ | — | — |
| WebTransport (HTTP/3) | ✓ | — | ✓ | ✓ | — | — |
| Mismo ejecutable para ambos extremos | ✓ | ✓ | ✓ | ✓ | `frpc` / `frps` separados | ✓ |
| Cliente y servidor en un proceso | ✓ Varias instancias | — | — | ✓ services / chains | — | — |
| Autenticación de conexión | Clave compartida | Usuario SSH / huella | mTLS / restricciones de ruta | Usuarios / plugins | Token / OIDC | Token por servicio |
| Interfaz de configuración | YAML | CLI + archivo JSON de autenticación | CLI + restricciones YAML | CLI / YAML / JSON | TOML / YAML / JSON | TOML |
| Configuración dinámica / recarga | Manual, por instancia | Archivo de autenticación automático | Restricciones / certificados automáticos | API web | Recarga de proxies `frpc` | Recarga automática de servicios |
| Proxy SOCKS5 (destinos dinámicos) | ✓ | ✓ | ✓ | ✓ | Plugin integrado | — |
| Límites de ancho de banda | — | — | — | ✓ | ✓ | — |
| API de gestión / Prometheus | — / — | — / — | — / — | ✓ / ✓ | ✓ / ✓ | — / — |

Este proyecto se centra en **destinos con nombre configurados simétricamente, varias instancias en un proceso y distintos transportes HTTP**. GOST y frp ofrecen más funciones de proxy y operación; wstunnel también admite WebTransport.

<details>
<summary>Alcance y referencias oficiales</summary>

- Local / inverso describe dónde escucha la aplicación, independientemente del tráfico bidireccional TCP. El visitor de frp permite acceder a servicios privados y no equivale al modelo simétrico `forwards` / `targets` de este proyecto.
- Usar el mismo ejecutable en ambos extremos no implica ejecutar ambos roles en un proceso. GOST combina services / chains para aceptar conexiones e iniciar reenvíos.
- HTTP/1.1 normal transporta datos del túnel en solicitudes HTTP; se excluyen los proxies de sitios web y CONNECT. PHT de GOST usa GET / POST. QUIC nativo tampoco equivale a WebTransport: frp admite QUIC, pero no figura como compatible con WebTransport.
- La recarga se limita al alcance documentado; no implica actualizar todos los parámetros sin interrupción. Las instancias modificadas de este proyecto pierden sus sesiones existentes. No se ha comparado el rendimiento de los competidores en el mismo entorno.

Referencias oficiales: [Funciones y autenticación de Chisel](https://github.com/jpillora/chisel#readme) · [Transportes y restricciones de wstunnel](https://github.com/erebe/wstunnel#readme) · [GOST PHT](https://gost.run/en/tutorials/protocols/pht/) / [WebTransport](https://gost.run/en/tutorials/protocols/http3/) / [configuración dinámica](https://gost.run/en/tutorials/api/config/) / [modelo de servicios](https://gost.run/en/concepts/service/) · [Configuración de frp](https://gofrp.org/en/docs/features/common/configure/) / [transporte](https://gofrp.org/en/docs/reference/client-configures/) / [recarga y plugins](https://github.com/fatedier/frp#readme) · [Funciones de rathole](https://github.com/rathole-org/rathole#readme) / [configuración del transporte](https://github.com/rathole-org/rathole/blob/main/src/config.rs) / [modos de ejecución](https://github.com/rathole-org/rathole/blob/main/src/lib.rs).

</details>

## Rendimiento y pruebas

**Entorno:** 2026-12-11, Apple M1 Max / macOS arm64, compilación release y cuatro hilos por proceso del túnel. Conexión local directa; tres rondas consecutivas por canal, con 3 segundos de carga sostenida por ejecución. Las celdas muestran medianas de las métricas de cada ronda.

**Canales:** WS/WSS, HTTP/1.1, HTTP/2 y sus variantes TLS, más WebTransport (HTTP/3 / QUIC + TLS). Todos usan el mismo ejecutable compilado con el código optimizado; estas cifras no corresponden a los paquetes publicados de v0.7.0. El modo `auto` prioriza WS/WSS.

**Latencia TCP · cuanto menor, mejor**

| Canal | Sin carga 64 B P95 (ms) | Sin carga 16 KiB P95 (ms) | Mixta 32 P95 (ms) | Lector detenido P95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Referencia directa (sin túnel) | 0.161 | 0.106 | 43.991 | 0.173 |
| WS | 0.390 | 0.189 | 155.215 | 0.459 |
| WSS | 0.352 | 0.186 | 149.966 | 0.427 |
| HTTP/1.1 | 0.369 | 0.168 | 161.462 | 0.364 |
| HTTP/1.1 + TLS | 0.360 | 0.217 | 161.801 | 0.375 |
| HTTP/2 | 0.346 | 0.199 | 12.396 | 0.448 |
| HTTP/2 + TLS | 0.394 | 0.218 | 11.325 | 0.454 |
| WebTransport | 0.380 | 0.522 | 6.395 | 0.481 |

**Caudal TCP · cuanto mayor, mejor**

| Canal | Subida (Mbps) | Descarga (Mbps) | Dúplex total (Mbps) | Mixta 32 (Mbps) |
| --- | ---: | ---: | ---: | ---: |
| Referencia directa (sin túnel) | 51753.2 | 43032.1 | 53129.6 | 27768.4 |
| WS | 18305.8 | 13208.1 | 17724.4 | 10033.1 |
| WSS | 11908.2 | 11824.3 | 12344.2 | 10190.5 |
| HTTP/1.1 | 14760.2 | 11199.8 | 13567.1 | 9376.0 |
| HTTP/1.1 + TLS | 9841.4 | 11878.9 | 15235.1 | 9609.9 |
| HTTP/2 | 15449.0 | 9488.8 | 9198.6 | 10466.3 |
| HTTP/2 + TLS | 14001.8 | 11645.5 | 12726.3 | 10260.0 |
| WebTransport | 996.0 | 1005.9 | 1279.3 | 1122.9 |

**Recursos · carga mixta de 32 descargas, suma de ambos procesos**

| Canal | CPU (núcleos) | RSS (MiB) |
| --- | ---: | ---: |
| WS | 1.46 | 46.5 |
| WSS | 2.28 | 52.5 |
| HTTP/1.1 | 1.80 | 113.3 |
| HTTP/1.1 + TLS | 2.44 | 122.0 |
| HTTP/2 | 3.10 | 116.5 |
| HTTP/2 + TLS | 3.98 | 96.0 |
| WebTransport | 2.58 | 53.1 |

La carga mixta combina 32 descargas sin límite y una conexión de eco de 64 B. El caudal alcanzado varía por canal: **no es una clasificación de latencia con la misma tasa de tráfico**. El caso del lector detenido mide el eco en una conexión independiente mientras otra deja de leer. P95 cubre aproximadamente el 95% de las respuestas medidas; RSS es una instantánea tras la carga, no el máximo.

La matriz tuvo 86 ejecuciones: 85 correctas y una con tiempo de espera agotado. El caso fallido se detalla en el apartado inverso/Nginx.

<details>
<summary>Disponibilidad de conexión, muestras y metodología</summary>

La sesión de control ya está establecida. Se mide cuándo la conexión de aplicación está lista, sin incluir el arranque ni un nuevo establecimiento de sesión de control. Cada ronda tiene una muestra de la primera conexión, diez de conexiones posteriores y 200 por escenario sin carga o con lector detenido.

| Canal | Primera lista (ms) | Posteriores P95 (ms) |
| --- | ---: | ---: |
| Referencia directa (sin túnel) | 0.575 | 0.291 |
| WS | 2.392 | 1.820 |
| WSS | 4.856 | 3.225 |
| HTTP/1.1 | 3.260 | 1.988 |
| HTTP/1.1 + TLS | 7.246 | 4.943 |
| HTTP/2 | 2.476 | 1.894 |
| HTTP/2 + TLS | 2.848 | 1.926 |
| WebTransport | 2.614 | 1.748 |

| Canal | Muestras mixtas mín. | Muestras mixtas máx. | Mixta P95 mín. (ms) | Mixta P95 máx. (ms) |
| --- | ---: | ---: | ---: | ---: |
| Referencia directa (sin túnel) | 75 | 117 | 39.435 | 46.583 |
| WS | 25 | 26 | 145.610 | 215.106 |
| WSS | 25 | 28 | 139.617 | 216.855 |
| HTTP/1.1 | 21 | 29 | 154.749 | 320.196 |
| HTTP/1.1 + TLS | 23 | 24 | 154.037 | 229.849 |
| HTTP/2 | 265 | 279 | 11.982 | 12.655 |
| HTTP/2 + TLS | 291 | 296 | 11.184 | 11.478 |
| WebTransport | 772 | 827 | 6.199 | 6.667 |

Cada eco espera su respuesta. El P95 indicado es la mediana de los P95 de cada ronda, no un percentil de muestras agrupadas. El caudal cuenta bytes de aplicación en Mbps decimales e incluye el vaciado; dúplex suma ambos sentidos. CPU excluye el generador y el destino. La referencia directa no tiene procesos del túnel, por lo que se omiten sus recursos.

</details>

<details>
<summary>Reenvío inverso y dos capas de Nginx</summary>

La carga dura 3 segundos. Los casos inversos y UDP con proxy tienen una ejecución; TCP HTTP/2 con proxy tiene tres con TLS y tres sin TLS; los demás casos TCP con proxy tienen una. En sentido inverso, la aplicación conecta al puerto del servidor y accede a un destino del cliente. Ambas capas de Nginx 1.28.0 reescriben rutas. HTTP/2 solo cubre el tramo entre cliente y proxy exterior; los tramos internos usan HTTP/1.1. TLS termina en el proxy exterior. El proxy HTTP convencional no transporta WebTransport; sus celdas muestran «—».

**Latencia TCP · cuanto menor, mejor**

| Canal | Mixta inversa P95 (ms) | Mixta Nginx P95 (ms) |
| --- | ---: | ---: |
| WS | 154.719 | 367.844 |
| WSS | 158.036 | 295.046 |
| HTTP/1.1 | 160.036 | 410.484 |
| HTTP/1.1 + TLS | 233.639 | 247.442 |
| HTTP/2 | 17.686 | 18093.854 |
| HTTP/2 + TLS | 26.245 | — |
| WebTransport | 6.983 | — |

**Caudal TCP · cuanto mayor, mejor**

| Canal | Descarga inversa (Mbps) | Mixta inversa (Mbps) | Descarga Nginx (Mbps) | Mixta Nginx (Mbps) |
| --- | ---: | ---: | ---: | ---: |
| WS | 13050.7 | 10115.9 | 6871.0 | 6064.0 |
| WSS | 11225.0 | 9809.6 | 8071.3 | 5903.7 |
| HTTP/1.1 | 13656.4 | 8758.3 | 6312.4 | 5520.0 |
| HTTP/1.1 + TLS | 9822.3 | 9103.4 | 7106.4 | 5920.6 |
| HTTP/2 | 9038.3 | 12297.9 | 6884.1 | 220.1 |
| HTTP/2 + TLS | 11383.2 | 10844.5 | 7550.4 | — |
| WebTransport | 1071.3 | 1001.7 | — | — |

La saturación de HTTP/2 con proxy produjo pausas de varios segundos y solo tres ecos por carga mixta completada. Una de las tres ejecuciones de HTTP/2 + TLS no terminó de vaciar los datos en 30 segundos: su agregado mixto muestra «—». Se conservan ambas ejecuciones correctas y el registro del fallo. Con tan pocas muestras, P95 no es estadísticamente estable.

| Canal | Muestras inversas | Muestras Nginx mín. | Muestras Nginx máx. |
| --- | ---: | ---: | ---: |
| WS | 26 | 16 | 16 |
| WSS | 25 | 17 | 17 |
| HTTP/1.1 | 22 | 16 | 16 |
| HTTP/1.1 + TLS | 22 | 17 | 17 |
| HTTP/2 | 221 | 3 | 3 |
| HTTP/2 + TLS | 170 | — | — |
| WebTransport | 729 | — | — |

</details>

<details>
<summary>UDP: canales, reenvío inverso y paquetes grandes</summary>

UDP es el protocolo de aplicación reenviado. Ocho orígenes y 3 segundos de carga por caso. Paquetes normales: 1024 B, oferta total de 20000 paquetes/s, lotes de hasta 16 y 350 ms extra de recepción. Paquetes grandes: 8192 B, 1000 paquetes/s, lotes de 1 y 2 segundos extra. Los valores locales normales son medianas de tres rondas; los demás casos tienen una ejecución. La referencia directa no tiene casos inversos ni con proxy, indicados con «—».

WebTransport usa QUIC Datagram para paquetes pequeños y flujos fiables para los grandes; los demás canales usan flujos fiables. El caudal solo cuenta respuestas durante la carga; RTT y faltantes incluyen la recepción extra. **La tasa fija no mide el ancho de banda UDP máximo.** Los flujos fiables no garantizan UDP sin pérdidas de extremo a extremo.

**Latencia UDP · cuanto menor, mejor**

| Canal | 1024 B P95 (ms) | 8192 B P95 (ms) | Inverso P95 (ms) | Nginx P95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Referencia directa (sin túnel) | 2.386 | 1.288 | — | — |
| WS | 4.791 | 4.694 | 4.761 | 7.277 |
| WSS | 4.733 | 4.851 | 4.775 | 6.511 |
| HTTP/1.1 | 4.836 | 5.171 | 4.801 | 7.113 |
| HTTP/1.1 + TLS | 4.851 | 6.157 | 4.741 | 3.075 |
| HTTP/2 | 4.679 | 6.241 | 4.609 | 7.156 |
| HTTP/2 + TLS | 4.573 | 5.617 | 5.499 | 6.569 |
| WebTransport | 4.341 | 4.307 | 4.336 | — |

**Caudal UDP · cuanto mayor, mejor**

| Canal | 1024 B entregados (Mbps) | 8192 B entregados (Mbps) | Inverso entregados (Mbps) | Nginx entregados (Mbps) |
| --- | ---: | ---: | ---: | ---: |
| Referencia directa (sin túnel) | 163.9 | 65.5 | — | — |
| WS | 163.6 | 65.5 | 163.9 | 163.9 |
| WSS | 163.6 | 65.4 | 163.7 | 163.9 |
| HTTP/1.1 | 163.9 | 65.5 | 163.9 | 163.9 |
| HTTP/1.1 + TLS | 163.9 | 65.5 | 163.6 | 163.9 |
| HTTP/2 | 163.6 | 65.5 | 163.9 | 163.9 |
| HTTP/2 + TLS | 163.7 | 65.5 | 163.8 | 163.9 |
| WebTransport | 163.9 | 65.5 | 163.9 | — |

**Paquetes faltantes · máximo de las tres rondas principales, sin ocultar valores atípicos**

| Canal | 1024 B faltantes (%) | 8192 B faltantes (%) | Inverso faltantes (%) | Nginx faltantes (%) |
| --- | ---: | ---: | ---: | ---: |
| Referencia directa (sin túnel) | 0.000 | 0.000 | — | — |
| WS | 0.000 | 0.000 | 0.035 | 0.000 |
| WSS | 0.000 | 0.000 | 0.000 | 0.027 |
| HTTP/1.1 | 0.000 | 0.000 | 0.000 | 0.000 |
| HTTP/1.1 + TLS | 0.000 | 0.000 | 0.000 | 0.000 |
| HTTP/2 | 0.030 | 0.000 | 0.000 | 0.000 |
| HTTP/2 + TLS | 0.000 | 0.000 | 0.020 | 0.000 |
| WebTransport | 0.000 | 0.000 | 0.000 | — |

</details>

<details>
<summary>Alcance de validación y registros completos</summary>

La regresión local release existente tuvo **148 pruebas superadas, 0 fallidas**, con Clippy, formato y compilación correctos. Esta ronda añadió las tres pruebas con Nginx real: reescritura de rutas, TLS, cierre parcial, latidos en reposo y reinicio del proxy. Todas pasaron.

Esta matriz no mide rendimiento en Linux / Windows, WAN real, Ingress, el punto de producción, pérdida aleatoria ni estabilidad prolongada. Los resultados adicionales de WebTransport con mayor concurrencia o red limitada se mantienen en un informe independiente.

[Todos los escenarios y registros originales](benchmarks/results/channel-matrix-20261211/README.md) · [Pruebas funcionales de Nginx](benchmarks/results/channel-matrix-20261211/nginx-validation.log) · [WebTransport: concurrencia y red limitada](docs/WEBTRANSPORT-FAIRNESS.md)

</details>

## Más documentación

Las guías detalladas y los comentarios de los ejemplos siguientes están actualmente en **chino simplificado**.

| Tarea | Guía / ejemplo |
| --- | --- |
| Configurar cada extremo | [Servidor](config/server.yml) · [Cliente](config/client.yml) |
| Ejecutar varias instancias o ajustar parámetros | [Uso mixto](config/multi.yml) · [Configuración completa, con TLS](config/full.yml) |
| Activar WebTransport | [Despliegue y límites](deploy/WEBTRANSPORT.md) · [Servidor](config/webtransport-server.yml) · [Cliente](config/webtransport-client.yml) |
| Usar un proxy dinámico SOCKS5 | [Ejemplo SOCKS5](config/socks5.yml) |
| Reenviar UDP | [Configuración y límites de UDP](deploy/UDP.md) |
| Mantener el programa en ejecución en Linux | [Despliegue y systemd](deploy/LINUX.md) |
| Ejecutar en Windows | [Inicio y recarga con PowerShell](deploy/WINDOWS-AMD64.md) |
| Consultar las mediciones | [Resumen de escenarios](#rendimiento-y-pruebas) · [Registros originales](benchmarks/results/channel-matrix-20261211/README.md) |
| Compilar desde el código fuente | [Instrucciones de compilación](docs/BUILDING.md) |
| Usar proxies inversos | [Varias capas de Nginx](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| Acceder a los puertos 22 / 3000 / 3306 mediante `/helloworld` | [Ejemplo de despliegue](deploy/nbfeyy/DEPLOY.md) |

Cada capa de Nginx debe reenviar las cabeceras Upgrade de WebSocket y desactivar el almacenamiento en búfer de solicitudes y respuestas. El tiempo de espera por inactividad del proxy debe superar el intervalo entre latidos; las plantillas usan **un latido cada 15 segundos / un tiempo de espera de 60 segundos**.
