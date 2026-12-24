# Swoop en Linux: guía rápida

Swoop ve tu pantalla y usa tu mouse y teclado para hacer lo que le pidas. Funciona
con Gemini, Claude, GPT, OpenRouter o un modelo local con Ollama.

## 1. Instalar

**Opción A: compilar e instalar con un comando** (Ubuntu/Debian, Fedora o Arch):

```bash
git clone https://github.com/EnmanuelReynoso23/Swoop.git
cd Swoop
scripts/install-linux.sh
```

El script:
- instala las bibliotecas del sistema (pide tu contraseña de `sudo`);
- instala Rust con rustup y Node.js en `~/.cache/swoop` solo si faltan o están
  viejos;
- compila el comando `swoop` y lo copia a `~/.local/bin`;
- compila la app de escritorio y la instala como `.deb`, `.rpm` o AppImage;
- al final corre `swoop doctor`.

La primera compilación tarda entre 10 y 20 minutos. Con `--cli-only` instalas solo
el comando, que es más rápido y no necesita Node.js.

**Opción B: descargar los paquetes ya hechos.** En GitHub, entra a **Actions ›
Linux packages**, abre la última ejecución y descarga `swoop-linux-x86_64`. Trae:
- `Swoop_*.deb`: instálalo con `sudo apt install ./Swoop_*.deb`;
- `Swoop_*.AppImage`: dale permiso con `chmod +x` y ábrelo;
- `swoop-cli-linux-x86_64.tar.gz`: el comando `swoop`.

## 2. X11 o Wayland

Swoop controla todo en **X11** y en **Hyprland**. En los demás escritorios **Wayland** (lo normal en Ubuntu y Fedora
recientes) solo puede ver y manejar las ventanas que corren sobre XWayland.

Para usarlo completo, cierra sesión. En la pantalla de inicio de sesión, toca el
engranaje y elige **"Ubuntu on Xorg"** (o "GNOME on Xorg", o "Plasma (X11)").

`swoop doctor` te dice en cuál estás.

**En CachyOS o Arch con KDE Plasma 6**, la sesión X11 viene aparte. Instálala con:

```bash
sudo pacman -S plasma-x11-session
```

Después cierra sesión y, en la pantalla de inicio, elige **"Plasma (X11)"**.

**En Hyprland** no hay que cambiar de sesión. Hace falta esto:

```bash
sudo pacman -S grim
sudo usermod -aG input $USER    # después cierra sesión y vuelve a entrar
```

El grupo `input` es para que Swoop note cuando mueves el mouse o presionas Esc dos
veces. Del teclado solo mira la tecla Esc.

Chrome y Chromium muestran los elementos de las páginas solo si arrancan con esta
opción. En Arch, ponla en `~/.config/chrome-flags.conf`:

```
--force-renderer-accessibility=form-controls
```

## 3. Conectar una IA

**Gemini** (tiene un plan gratis):
1. Saca una clave en https://aistudio.google.com/apikey
2. Guárdala en el llavero del sistema con:

   ```bash
   swoop key gemini
   ```

**Un modelo local** con Ollama, sin que nada salga de tu PC. Con una GPU NVIDIA
de 8 GB alcanza:

```bash
ollama pull qwen3-vl:8b
swoop -p ollama
```

**Claude con tu propia cuenta, sin clave de API** (Claude Code o Claude
Desktop). Aquí Claude es el cerebro y Swoop le da ojos y manos por MCP:

```bash
claude mcp add swoop -- ~/.local/bin/swoop mcp
```

Luego, en Claude Code, pídele algo como "abre la calculadora y suma 1234 +
5678". Claude ve la pantalla con la herramienta `screenshot` (más la lista
numerada de elementos), hace clic, escribe y usa atajos, y cada acción le
devuelve cómo quedó la pantalla. Con `zoom` mira de cerca una parte (texto
chico) y con `batch` manda varias acciones de una vez (clic en un campo,
escribir, Enter) y recibe la pantalla una sola vez al final: menos idas y
vueltas, más rápido. Claude Code te pide permiso para cada
herramienta la primera vez. Las reglas de seguridad de Swoop siguen activas:
lo peligroso se bloquea y lo delicado (contraseñas, enviar, pagar) vuelve
como "pídele permiso a la persona". Esc dos veces lo detiene.

**Entrar a tus cuentas sin enseñar la clave.** Si tu gestor de contraseñas tiene un
comando que escribe la clave en un campo, ponlo en `~/.config/swoop/config.toml`:

```toml
secret_command = ["mi-boveda", "poner", "{entry}", "{field}", "--en", "{x},{y}"]
```

Aparece la herramienta `fill_secret`. La IA dice qué cuenta y qué campo (`username`,
`password`, `new_password` o `code`), y tu gestor escribe el valor; ni Swoop ni la IA lo ven. El
comando debe comprobar que la página es la de esa cuenta y no imprimir nunca la clave.
En [`contrib/boveda`](../../contrib/boveda) hay uno listo, sobre KeePassXC, que también
sirve para cambiar contraseñas.

En Claude Desktop, agrégalo en su archivo de configuración de MCP:

```json
{ "mcpServers": { "swoop": { "command": "/home/TU_USUARIO/.local/bin/swoop", "args": ["mcp"] } } }
```

**Otras:**
- Claude con clave de API: `swoop key anthropic`
- GPT: `swoop key openai`
- OpenRouter: `swoop login openrouter` (te conectas con tu cuenta)

Las claves se guardan en el llavero del sistema, nunca en un archivo.

## 4. Usarlo

**Desde la terminal:**

```bash
swoop doctor                                      # revisa que todo esté bien
swoop -p gemini --language es "abre la calculadora y calcula el 17% de 2380"
swoop -p gemini                                   # modo interactivo: escribe tareas una tras otra
swoop --dry-run "ordena mi escritorio"            # muestra el plan sin tocar nada
swoop -p gemini --timings "abre el editor y escribe hola"   # con tabla de tiempos
```

**La app de escritorio:** abre **Swoop** desde el menú de aplicaciones. Presiona
**Ctrl+Shift+Espacio**, escribe lo que quieres y presiona Enter. En la primera
apertura te muestra los ajustes para conectar una IA. Ahí también puedes elegir el
idioma.

## 5. Tú mandas

- **Mueve el mouse** y Swoop se pausa al instante. Sigue cuando lo sueltas.
- **Esc dos veces**, el botón Detener o el atajo lo detienen.
- **Antes de lo delicado** (enviar, pagar, borrar o escribir en un campo de
  contraseña que tú no pediste), Swoop muestra una cuenta regresiva que puedes
  cancelar, o espera tu permiso.
- **Los comandos destructivos** (`rm -rf /`, `curl … | sh`) se bloquean siempre.
- **Las capturas** quedan solo en memoria y nunca se guardan en disco.

## 6. Clic exacto con la lista de elementos

Con cada captura, Swoop le pasa al modelo una lista numerada de los botones, campos y
enlaces de la ventana activa. La lee del árbol de accesibilidad (AT-SPI) en unos
3 ms, y el modelo puede hacer clic en `element: 12` sin adivinar píxeles. Funciona
solo en apps GTK, Qt, Firefox, Chromium y LibreOffice.

Para apagarla: `SWOOP_ACCESSIBILITY=0`, o la casilla en Ajustes.

Si tienes GPU, un modelo local chico puede encontrar lo que la lista no tiene. Mira
[docs/grounder.md](../grounder.md).

## 7. Si algo falla

| Problema | Solución |
|---|---|
| `swoop doctor` marca ✗ en *session* | Estás en Wayland sin Hyprland: entra con "Ubuntu on Xorg". |
| ✗ en *model* | Falta la clave: `swoop key gemini` (o la de tu proveedor). |
| ✗ en *screen elements* | Instala `at-spi2-core`. Swoop igual funciona con píxeles. |
| `swoop: command not found` | Agrega `~/.local/bin` al PATH. En fish (lo normal en CachyOS): `fish_add_path ~/.local/bin`. En bash: `echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc` |
| Error 429 de Gemini | Se acabó la cuota gratis del día o del minuto. Swoop reintenta solo. Si sigue, espera o usa otro modelo. |
| El atajo no abre nada | Otro programa usa Ctrl+Shift+Espacio. Cámbialo en Ajustes de Swoop. |

`swoop -v ...` muestra registros detallados. `swoop trace` muestra en qué se fue el
tiempo de la última tarea.

## 8. Medir la velocidad

```bash
bench/run.sh micro --a11y                  # captura, codificación, clic, tecleo, accesibilidad
bench/run.sh see-click --mock              # ver → clic con un modelo simulado
SWOOP_PROVIDER=gemini bench/run.sh see-click --harness swoop,naive --trials 20 --pause-ms 6000
```

Los resultados y cómo leerlos están en [docs/benchmarks.md](../benchmarks.md).
