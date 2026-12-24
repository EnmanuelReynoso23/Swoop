# boveda: contraseñas que la IA usa sin verlas

Un comando sobre KeePassXC para `fill_secret` de Swoop. La IA dice qué cuenta y qué
campo, y `boveda` escribe el valor. Por ahora funciona con Hyprland y Google Chrome.

## Instalar (Arch)

```bash
sudo pacman -S keepassxc libsecret ydotool wtype wl-clipboard zenity
install -m755 contrib/boveda/boveda ~/.local/bin/boveda
boveda iniciar     # crea la bóveda; la clave maestra queda en el llavero del sistema
boveda maestra     # enséñala una vez y anótala en papel
```

En `~/.config/swoop/config.toml`, con la ruta completa:

```toml
secret_command = ["/ruta/a/boveda", "poner", "{entry}", "{field}", "--pantalla", "{x},{y}"]
```

## Antes de escribir comprueba

- que Chrome está delante y la página es `https` del dominio guardado en esa cuenta;
- que el campo está vacío, para no escribir en otro sitio;
- que la ventana no cambió.

Cada uso queda anotado, sin claves, en `~/.local/state/boveda/uso.log`.

## Cambiar una contraseña

1. `boveda preparar-cambio SITIO` guarda una clave nueva aparte. La actual no se toca.
2. En la página de cambio, `fill_secret` escribe `password` en "contraseña actual" y
   `new_password` en "nueva" y en "repetir".
3. Cierra la sesión y entra con `new_password`.
4. Si entró: `boveda confirmar-cambio SITIO`. La anterior queda en `SITIO (anterior)`.
   Si la página no la aceptó: `boveda cancelar-cambio SITIO`.

La clave nueva se guarda antes de tocar la página, así que un corte a la mitad no te
deja fuera de la cuenta. Si el sitio no admite símbolos, usa `--sin-simbolos`.

## Traer las claves de Chrome

Expórtalas a un CSV desde `chrome://password-manager/settings`, ejecuta
`boveda importar ARCHIVO.csv` y borra el CSV: tiene todas las claves a la vista.

## Límites

- Quien controle tu sesión abierta puede usar la bóveda: la clave maestra está en el
  llavero. Deja fuera los bancos.
- Haz una copia del archivo `.kdbx`: sin él, las claves se pierden.
