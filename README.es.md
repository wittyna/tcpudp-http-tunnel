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
| Consultar las mediciones | [Rendimiento y límites de WebTransport](docs/WEBTRANSPORT-PERFORMANCE.md) |
| Compilar desde el código fuente | [Instrucciones de compilación](docs/BUILDING.md) |
| Usar proxies inversos | [Varias capas de Nginx](deploy/nginx-chain.conf) · [Ingress](deploy/ingress-nginx.yaml) |
| Acceder a los puertos 22 / 3000 / 3306 mediante `/helloworld` | [Ejemplo de despliegue](deploy/nbfeyy/DEPLOY.md) |

Cada capa de Nginx debe reenviar las cabeceras Upgrade de WebSocket y desactivar el almacenamiento en búfer de solicitudes y respuestas. El tiempo de espera por inactividad del proxy debe superar el intervalo entre latidos; las plantillas usan **un latido cada 15 segundos / un tiempo de espera de 60 segundos**.
