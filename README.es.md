<p align="center">
  <img src="apps/desktop/src-tauri/icons/128x128.png" width="96" alt="Logo de Swoop">
</p>

<h1 align="center">Swoop</h1>

<p align="center">
  <b>Dile a tu computadora qué hacer, y mira cómo lo hace.</b><br>
  Un agente open source que usa tu computadora en tiempo real, en Windows, macOS y Linux.<br>
  Funciona con cualquier modelo de IA, en la nube o en tu propia computadora.
</p>

<p align="center"><a href="README.md">Read in English</a></p>

---

Swoop ve tu pantalla, mueve tu mouse y escribe con tu teclado para hacer cosas
mientras tú miras. Aprietas un atajo, escribes lo que quieres ("renombra estos
archivos por fecha", "busca el vuelo más barato a Lima el viernes", "muéstrame dónde
está la opción de exportar") y Swoop empieza a actuar de inmediato. Puedes corregirlo
a mitad de camino, tomar el control moviendo el mouse, o detenerlo al instante.

Ya existen agentes cerrados así, pero funcionan en un solo sistema operativo, exigen
un plan pago y están bloqueados en algunos países. Swoop es software libre para todo
el mundo: todas las plataformas, todos los modelos, sin bloqueos por región.

## Qué hace hoy

- **Barra de comandos** con un atajo global (`Ctrl+Shift+Espacio`, `⌘⇧Espacio` en
  macOS). El mismo atajo detiene a Swoop mientras trabaja.
- **Actúa mientras el modelo escribe.** Cada acción se ejecuta en cuanto el modelo
  termina de escribirla, sin esperar la respuesta completa. Se fomentan varias acciones
  por turno (clic, escribir, Enter).
- **Captura continua de pantalla** en memoria. Después de actuar, Swoop espera a que la
  pantalla *se asiente* (dos capturas casi iguales) en vez de dormir un tiempo fijo: las
  apps rápidas siguen rápidas y las lentas tienen el tiempo que necesitan.
- **Overlay en vivo** que muestra dónde va a hacer clic, los círculos, flechas, cajas y
  notas que dibuja para enseñarte, lo que te dice, y un botón Detener. Tú eliges los
  colores. Deja pasar tus clics, y en macOS y Windows queda fuera de la captura de
  pantalla, así que el modelo nunca lo ve.
- **Tú mandas.** Si mueves el mouse, Swoop se pausa al instante y sigue cuando paras.
  `Esc Esc`, el botón Detener o el atajo lo detienen.
- **Seguridad primero.** Los comandos destructivos (`rm -rf /`, `curl … | sh`, formatear
  discos) se bloquean. Los riesgosos, y todo lo que el modelo marque como difícil de
  deshacer (enviar, pagar, borrar), tienen una cuenta regresiva que puedes cancelar, o
  esperan tu aprobación. El texto en pantalla se trata como datos, nunca como órdenes.
- **Privado.** Las capturas quedan en memoria y nunca se guardan en disco. Las API keys
  van al llavero del sistema, nunca a un archivo de configuración. Con un modelo local,
  nada sale de tu computadora.
- **Cualquier modelo.** Claude, GPT, Gemini, todo lo de OpenRouter, y modelos locales
  con Ollama, LM Studio o vLLM.

## Conecta una IA

| Proveedor | Cómo conectarlo | Modelo por defecto |
| --- | --- | --- |
| `anthropic` (Claude) | API key | `claude-sonnet-5-5` |
| `openai` | API key | `gpt-6.1-terra` |
| `gemini` | API key (gratis en Google AI Studio) | `gemini-3.8-flash` |
| `openrouter` | **Inicia sesión con tu cuenta de OpenRouter** (OAuth) o API key: una cuenta para Claude, GPT, Gemini, Llama, Qwen… | eliges uno |
| `ollama` | Nada: local y gratis | `qwen3-vl:8b` |
| `lmstudio`, `vllm`, `custom` | Cualquier servidor compatible con OpenAI | eliges uno |

Swoop solo usa los métodos oficiales de inicio de sesión de cada empresa. "Iniciar
sesión con ChatGPT" y con Google están planeados para cuando se puedan ofrecer dentro
de los términos de esas empresas. Claude se usa con API key o a través de OpenRouter:
Anthropic no permite usar las suscripciones en apps de terceros.

## Empezar

Swoop es nuevo. Todavía no hay instaladores, así que se compila desde el código.
Necesitas [Rust](https://rustup.rs) 1.85+ y, para la app de escritorio,
[Node.js](https://nodejs.org) 20+.

**Linux** necesita además algunas librerías del sistema (nombres de Debian/Ubuntu):

```bash
sudo apt install pkg-config clang libclang-dev libssl-dev libdbus-1-dev \
  libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev \
  libxdo-dev libxtst-dev libxi-dev libxrandr-dev libxcb1-dev libxcb-randr0-dev libxcb-shm0-dev \
  libpipewire-0.3-dev libgbm-dev libegl-dev
```

### App de escritorio

```bash
cd apps/desktop
npm install
npm run tauri dev        # o: npm run tauri build  (crea un instalador)
```

La primera vez, Swoop abre sus ajustes para que conectes una IA. Después: aprieta el
atajo, escribe y presiona Enter.

### Línea de comandos

```bash
cargo build --release -p swoop-cli
./target/release/swoop key anthropic                 # guarda una clave en el llavero
./target/release/swoop doctor                        # revisa captura, input y modelo
./target/release/swoop --language es "abre la calculadora y calcula el 17% de 2380"
./target/release/swoop -p ollama                     # modo interactivo con un modelo local
./target/release/swoop login openrouter              # inicia sesión en vez de usar clave
./target/release/swoop --dry-run "ordena mi escritorio"   # ve el plan sin tocar nada
```

Los ajustes están en un `config.toml` (`swoop config` dice dónde). Las variables de
entorno tienen prioridad: `SWOOP_PROVIDER`, `SWOOP_MODEL`, `SWOOP_BASE_URL`,
`SWOOP_LANGUAGE`, `SWOOP_SAFETY`, `SWOOP_CONFIRM`, `SWOOP_MOUSE_SPEED`.

## Por plataforma

- **macOS:** permite a Swoop en *Ajustes del Sistema › Privacidad y seguridad*, en
  **Grabación de pantalla** y **Accesibilidad**.
- **Windows:** Windows no deja que una app normal controle apps que corren como
  administrador. Para esas, ejecuta Swoop como administrador.
- **Linux:** X11 funciona completo, y también **Hyprland** en Wayland (necesita `grim` y
  tu usuario en el grupo `input`; mira la [guía](docs/es/linux.md)). En otros escritorios
  Wayland, Swoop solo maneja ventanas XWayland. En Linux el overlay no se puede ocultar de la captura, así que se le pide al
  modelo que ignore el panel de Swoop. Sin un gestor de ventanas con compositor, el
  overlay pasa a ser una pequeña ventana de estado.

## Estado

Esta es la primera versión (fase 1 del [plan](#plan)). El loop del agente, los
proveedores, las reglas de seguridad, el CLI y la app de escritorio están probados en
Linux, incluidas pruebas de punta a punta que escriben en la barra de comandos real y
verifican que se hizo clic de verdad en otra app. macOS y Windows se compilan en CI pero
todavía no se probaron en máquinas reales: los reportes son muy bienvenidos.

## Pruebas

```bash
cargo test                                  # más de 70 pruebas unitarias, sin pantalla
tests/e2e/run.sh                            # el CLI en una pantalla virtual (Linux, Xvfb)
tests/e2e/desktop.sh                        # la app de escritorio en una pantalla virtual
OVERLAY=full tests/e2e/desktop.sh           # igual, con el overlay transparente
```

Las pruebas de punta a punta levantan una pantalla virtual, una app con un botón en una
posición al azar, y un modelo simulado que de verdad mira las capturas de Swoop para
encontrarlo.

## Medir la velocidad

Swoop mide cada tarea: cada captura, cada respuesta del modelo, cada movimiento del
puntero y cada espera a que la pantalla se quede quieta. También guarda los tokens
que informa el modelo.

```bash
swoop --timings "abre la calculadora"   # línea de resumen y una tabla con cada etapa
swoop --trace "abre la calculadora"     # además guarda la traza en un archivo
swoop trace                             # muestra la última traza guardada
swoop trace --chrome tarea.json         # la exporta; abre tarea.json en ui.perfetto.dev
```

Cada tarea termina con una línea así:

```
⏱  1.0 s · 2 turns · 4 actions · model 227 ms · settle 245 ms · pointer 448 ms · Swoop 113 ms · 6.1k tokens
```

La cifra **Swoop** es el tiempo propio de Swoop: capturar la pantalla, codificar el
JPEG, armar el pedido, los clics y la escritura, y el resto del loop. La espera al
modelo, el desplazamiento del puntero, la espera a que la pantalla se asiente y tus
confirmaciones se cuentan aparte.

- **App de escritorio:** la píldora dice cuánto tardó cada tarea ("Listo · 1.0 s"). La
  sección **Velocidad** de los ajustes (`swoop-desktop --settings`) muestra las
  últimas 20 tareas: el tiempo p50 y p95, el tiempo hasta la primera acción, el tiempo
  propio de Swoop y una barra por tarea dividida en etapas.
- **Las trazas guardadas** vienen apagadas. Se encienden con `--trace`, con
  `traces = true` en la configuración, con `SWOOP_TRACES=1` o con la casilla en los
  ajustes. Se guardan en `~/.local/share/swoop/traces` (se conservan las 300 más
  nuevas).
- **Privacidad:** una traza tiene tiempos, tamaños, tokens y una etiqueta corta por
  acción (`click (640, 360)`, `type 11 chars`). Nunca guarda capturas de pantalla, tu
  instrucción ni el texto que escribió Swoop.
- **Costo:** los precios de los modelos cambian seguido, así que Swoop no trae una
  tabla de precios. Pon `price_input_per_mtok` y `price_output_per_mtok` (y, si
  quieres, `price_cached_per_mtok`), en US$ por millón de tokens, en la configuración o
  en los ajustes, y cada traza suma lo que costó la tarea.

## Benchmarks

`swoop-bench` mide a Swoop en una pantalla X11 real y desde afuera: una app de prueba
anota cuándo apareció un botón y cuándo lo apretaron.

```bash
bench/run.sh micro                              # captura, codificación, clic, escritura
bench/run.sh see-click --mock                   # ver → clic con un modelo simulado
bench/run.sh see-click --mock --harness naive   # el mismo modelo en un loop clásico
bench/run.sh see-click --mode reaction          # algo nuevo en pantalla → clic, con tu modelo
bench/run.sh tasks                              # SwoopBench-Linux: 20 tareas en apps reales
```

`bench/run.sh` levanta una pantalla virtual, así que los benchmarks nunca tocan tu
sesión. Los resultados, el método y las salvedades están en
[docs/benchmarks.md](docs/benchmarks.md).

## Plan

1. **Funciona de punta a punta** (esta versión): comandos de texto, acciones en
   streaming, overlay, takeover, confirmaciones, reglas de seguridad, llavero, inicio de
   sesión con OpenRouter.
2. **Voz y enseñanza:** hablarle a Swoop con transcripción en vivo e interrupciones, un
   modo "muéstrame cómo" más completo, onboarding de permisos, más formas de iniciar
   sesión.
3. **Velocidad:** grounding por árbol de accesibilidad (clic en elementos, no en
   píxeles), recortes de zonas cambiadas, modelos realtime de voz y video, y un benchmark
   público de latencia "ver → clic".
4. **Para todo el mundo:** un monitor de seguridad con IA y pruebas contra prompt
   injection, resultados en OSWorld, instaladores firmados con actualización automática
   y más idiomas.

## Contribuir

Toda contribución es bienvenida, grande o chica. Empieza por
[CONTRIBUTING.md](CONTRIBUTING.md) y [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Licencia

Doble licencia [MIT](LICENSE-MIT) o [Apache 2.0](LICENSE-APACHE), a tu elección.
