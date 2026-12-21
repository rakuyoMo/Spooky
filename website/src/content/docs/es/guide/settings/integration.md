---
title: "Integración"
description: "Elige herramientas externas de diff y de fusión, editores y terminales, y configura la integración con el Finder."
---

Spooky trabaja con otras apps de tu Mac: tu navegador, las apps de comparación y de fusión, los editores, un terminal y el Finder. Esta página muestra dónde se configura cada una.

## La página Integración {#integration-page}

:ui[app.name > settings.title] › :ui[settings.integration] tiene tres ajustes.

### Enlaces de github.com {#github-links}

En github.com, el botón que abre un repositorio en una app de escritorio envía un enlace a tu Mac. :ui[settings.github] decide qué app lo recibe. El menú muestra las apps de tu Mac que pueden abrir estos enlaces.

Selecciona Spooky, y estos enlaces abrirán el diálogo de clonación. Consulta [Clonar un repositorio](/guide/repositories/navigation/#link-clone).

### Agente SSH {#ssh-agent}

Un agente SSH mantiene listas las claves desbloqueadas. Spooky lo usa para iniciar sesión en servidores y remotos por SSH, y para firmar commits con claves SSH.

:ui[settings.sshAgent] tiene una sola opción, :ui[settings.sshAgent.system]. Spooky lo busca en este orden:

1. `SSH_AUTH_SOCK` entre tus propias variables de la página :ui[settings.environment] (consulta [Variables en este Mac](/guide/settings/general/#local-variables))
2. `SSH_AUTH_SOCK` de tu shell de inicio de sesión, si su lectura está activada allí
3. El agente que macOS inicia por ti

Para usar otro agente, como el de un gestor de contraseñas, define `SSH_AUTH_SOCK` en la página :ui[settings.environment] o en tu shell de inicio de sesión.

Si el agente no está en ejecución, aparece un botón de advertencia amarillo junto al menú. Haz clic en él para ver qué hacer.

:::note[Repositorios de servidor]
Spooky nunca reenvía tu agente a un servidor. El Git del servidor usa el agente y las claves de esa máquina.
:::

### Informes de fallos {#crash-reports}

Si Spooky se cerró de forma inesperada la última vez, al abrirlo de nuevo pregunta si quieres informar del fallo. Selecciona :ui[settings.crashReports.always] para saltarte la pregunta y abrir directamente la página de incidencias. Está desactivado al principio.

Consulta en [Informes de fallos](/reference/data-privacy/#crash-reports) qué contiene el informe.

## Botones de la barra de herramientas {#toolbar-buttons}

Un botón de la barra de herramientas ejecuta un script tuyo con un clic. :ui[app.name > settings.title > settings.toolbar] muestra los botones que has creado.

::screenshot[La página Barra de herramientas de la ventana de ajustes. La tabla muestra Desplegar en preproducción, Ejecutar pruebas y Cambiar vista Diff, cada uno con su icono y la primera línea de su script. Debajo de la tabla están los botones de añadir y de eliminar, y a la derecha hay un botón para editar.]{name="settings-toolbar-buttons" frame="window"}

- Para crear uno, haz clic en el botón de añadir. Elige un icono, ponle un nombre y escribe el script.
- Para cambiar uno, haz doble clic en él, o selecciónalo y haz clic en :ui[toolbarButtons.edit].
- Para eliminar uno, selecciónalo y haz clic en el botón de eliminar. Desaparece de la barra de herramientas de todas las ventanas.

::screenshot[El diálogo Editar botón de la barra de herramientas de Desplegar en preproducción. El icono es un avión de papel. El script ejecuta make deploy y después llama a spooky notify si sale bien o a spooky dialog si falla. Los botones son para cancelar y guardar.]{name="settings-toolbar-buttons-edit" frame="dialog"}

Para poner un botón en la barra de herramientas, selecciona :ui[menu.view > menu.customizeToolbar] y arrástralo adonde quieras. Si el nombre es demasiado largo, la barra de herramientas lo acorta con “…”. Deja el puntero sobre el botón para ver el nombre completo.

Al hacer clic en el botón:

- El script se ejecuta en este Mac, en la carpeta del repositorio.
- Se ejecuta con zsh. Si la primera línea empieza por `#!`, es esa línea la que elige el programa, por ejemplo `#!/usr/bin/env python3`. Para ejecutar un archivo de script que ya tienes, escribe un comando que lo ejecute, por ejemplo `sh ~/bin/deploy.sh`.
- Recibe las mismas variables que el Git de este Mac. Consulta [Variables en este Mac](/guide/settings/general/#local-variables).
- Si sale bien, no se muestra nada, salvo que el script le pida a Spooky que muestre algo. Si falla, Spooky muestra lo que ha escrito el script y su código de salida.

El script recibe además estas variables sobre el repositorio y la ventana actual. Una variable sin valor no se define.

| Variable | Valor |
|---|---|
| `SPOOKY_REPOSITORY_PATH` | La carpeta del repositorio. En un repositorio de servidor, su ruta en el servidor. |
| `SPOOKY_REPOSITORY_NAME` | El nombre de esa carpeta |
| `SPOOKY_SSH_HOST` | El alias de host de un repositorio de servidor |
| `SPOOKY_BRANCH` | La rama actual. No se define cuando HEAD está desacoplado. |
| `SPOOKY_HEAD` | El hash completo del commit al que apunta HEAD |
| `SPOOKY_UPSTREAM` | El upstream de la rama actual, por ejemplo `origin/main` |
| `SPOOKY_REMOTE` | El remoto en el que está el upstream. `origin` cuando no hay un upstream en un remoto. |
| `SPOOKY_REMOTE_URL` | La URL de fetch de ese remoto |
| `SPOOKY_DIFF_VIEW` | La vista del diff actual: `unified` o `side-by-side` |
| `SPOOKY_SIDEBAR_MODE` | El modo de la barra lateral en la disposición normal: `fixed` o `floating` |
| `SPOOKY_SIDEBAR_VISIBLE` | Si la barra lateral está visible en la ventana actual: `1` o `0` |

El script también puede pedirle a Spooky que muestre algo o controle la vista del diff y la barra lateral, con el comando `spooky`:

| Comando | Qué hace |
|---|---|
| `spooky notify <título> [<texto>]` | Spooky envía una notificación. Consulta [Notificaciones del sistema](/guide/advanced/queue-activity/#notifications). |
| `spooky dialog <título> [<mensaje>] [<contenido>]` | Se abre un cuadro de diálogo sobre la ventana del repositorio. El contenido aparece en :ui[toolbarButtons.dialog.details], donde puedes desplazarte por él y copiarlo. |
| `spooky diff-view <unified\|side-by-side\|toggle>` | Cambia la vista del diff a :ui[diff.view.unified] o a :ui[diff.view.sideBySide] en todas las ventanas de repositorio, o alterna entre ambas con `toggle`. Consulta [En una columna o en dos](/guide/work/diff/#views). |
| `spooky sidebar <fixed\|floating\|toggle\|show\|hide\|toggle-visibility>` | Cambia el modo de la barra lateral en la disposición normal en todas las ventanas de repositorio (`fixed`, `floating` o `toggle`), o muestra, oculta o alterna la barra lateral en la ventana actual (`show`, `hide` o `toggle-visibility`). Consulta [Presentación de la barra lateral](/guide/repositories/navigation/#sidebar-presentation). |

- Pon cada parte de `notify` y `dialog` entre comillas. Para mostrar contenido sin mensaje, deja el mensaje vacío, como en `spooky dialog "Listo" "" "$log"`.
- El script sigue ejecutándose mientras Spooky atiende el comando.
- Al igual que las variables de arriba, el comando solo está disponible para el script y los programas que este inicia. En un terminal, aparece “command not found”.
- Los scripts en otros lenguajes también pueden ejecutarlo. En Python, por ejemplo: `subprocess.run(["spooky", "notify", "Listo"])`.
- Si el comando se usa mal, muestra cómo usarlo y termina con el código 2.

Por ejemplo, este script despliega y después avisa de cómo ha ido:

```sh
if make deploy > deploy.log 2>&1; then
  spooky notify "Desplegado" "$SPOOKY_BRANCH ya está en preproducción"
else
  spooky dialog "Ha fallado el despliegue" "make deploy se ha detenido con un error." "$(cat deploy.log)"
fi
```

::screenshot[El diálogo que abre el script cuando falla el despliegue, con el icono de Spooky. El título es Ha fallado el despliegue y el mensaje, make deploy se ha detenido con un error. En Detalles aparece el registro del despliegue. El único botón es para cerrar.]{name="settings-toolbar-buttons-result" frame="dialog"}

También puedes alternar con un solo botón entre diffs en dos columnas con la barra lateral flotante oculta y diffs en una columna con la barra lateral fija visible:

```sh
if [ "$SPOOKY_DIFF_VIEW" = "side-by-side" ]; then
  spooky diff-view unified
  spooky sidebar fixed
  spooky sidebar show
else
  spooky diff-view side-by-side
  spooky sidebar floating
  spooky sidebar hide
fi
```

::screenshot[El diálogo Editar botón de la barra de herramientas de Cambiar vista Diff. El icono es una vista dividida. El script comprueba SPOOKY_DIFF_VIEW y alterna entre la vista unificada con la barra lateral fija visible y la vista en paralelo con la barra lateral flotante oculta. Los botones son para cancelar y guardar.]{name="settings-toolbar-buttons-layout" frame="dialog"}

Si solo quieres invertir la vista del diff y el modo de la barra lateral sin consultar el estado actual, bastan dos líneas con `toggle`:

```sh
spooky diff-view toggle
spooky sidebar toggle
```

:::note[Repositorios de servidor]
El script también se ejecuta en este Mac, en tu carpeta de inicio. Para ejecutar comandos en el servidor, usa ssh con las variables de arriba. Por ejemplo:

```sh
ssh "$SPOOKY_SSH_HOST" "cd '$SPOOKY_REPOSITORY_PATH' && make deploy"
```
:::

## Herramientas de comparación y de fusión {#diff-merge-tools}

Las herramientas se definen en la página :ui[settings.gitConfig].

| Ajuste | Qué hace |
|---|---|
| :ui[externalTool.diffTool] | La app que compara archivos. Al principio, :ui[externalTool.noneSelected]. |
| :ui[externalTool.directoryDiff] | Cuando comparas varios archivos, los abre como dos carpetas en una sola ventana. Solo Kaleidoscope lo admite. Las demás apps abren los archivos de uno en uno. Activado al principio. |
| :ui[externalTool.mergeTool] | La app que resuelve conflictos. Al principio, :ui[externalTool.noneSelected]. |
| :ui[externalTool.keepBackups] | Conserva el archivo tal como estaba antes de la fusión, a su lado y con `.orig` al final. Desactivado al principio. |

Spooky funciona con estas apps:

| App | Comparar | Fusionar |
|---|---|---|
| Araxis Merge | Sí | Sí |
| BBEdit | Sí | No |
| Beyond Compare | Sí | Sí |
| DeltaWalker | Sí | Sí |
| FileMerge | Sí | Sí |
| Kaleidoscope | Sí | Sí |
| P4Merge | Sí | Sí |
| TextMate | Sí | No |
| Visual Studio Code | Sí | Sí |

Los menús muestran también las apps que no están instaladas, pero no puedes elegirlas. Si usas una herramienta antes de elegir una, Spooky pregunta qué app usar.

Para usarlas, consulta [Comparar en otra app](/guide/work/diff/#external) y [Fusionar en otra app](/guide/work/conflicts/#merge-tool).

## Editores {#editors}

Spooky no tiene un ajuste de editor propio. Para abrir un archivo en otra app, haz clic derecho en él en la copia de trabajo y selecciona :ui[files.open] o :ui[files.openWith]. El submenú :ui[files.openWith] muestra las apps que pueden abrir el archivo, con la app predeterminada primero. El mismo submenú está en el árbol de archivos de un commit y en el asistente de conflictos.

En un repositorio de servidor, Visual Studio Code, Visual Studio Code Insiders y Cursor abren el archivo directamente en el servidor, si tienen instalada su extensión Remote SSH. Las demás apps reciben una copia. Cuando guardas, Spooky escribe tus cambios en el servidor. Consulta [Terminal y otras apps](/guide/server/local-location/#terminal).

## Terminal {#terminal}

:ui[settings.terminal], en la página :ui[settings.general], elige la app para :ui[action.openTerminal]. Spooky funciona con Terminal, iTerm, Warp, Ghostty, WezTerm, Otty y Rex. El menú muestra las que están instaladas y el otro terminal que hayas añadido. Al principio se usa Terminal.

::screenshot[Rex seleccionado como terminal en la página General de los ajustes de Spooky.]{name="settings-terminal" frame="closeup"}

Encontrarás :ui[action.openTerminal] en estos lugares:

- El menú :ui[menu.file]
- :ui[toolbar.terminal] en la barra de herramientas
- El menú de la copia de trabajo en la barra lateral
- El menú de un archivo o una carpeta en la lista de archivos de la copia de trabajo. El terminal se abre en esa carpeta, o en la carpeta en la que está el archivo.
- Los menús de los repositorios de la ventana Repositorios y de los clones recientes
- El menú de un worktree en la barra lateral
- Las [acciones rápidas](/guide/repositories/navigation/#quick-actions)

En un repositorio local, el terminal se abre en la carpeta de este Mac. En un repositorio de servidor, inicia sesión con SSH y va a la carpeta del servidor. Consulta [Terminal y otras apps](/guide/server/local-location/#terminal).

Si eliges [Rex](https://www.superlogical.com/rex), las carpetas de tu Mac se abren en una pestaña de Rex. Para un repositorio de servidor, Rex crea una sesión local y se conecta por SSH con el alias de host existente. Para abrir repositorios de servidor hace falta Rex 0.1.0-preview.28 o posterior.

macOS pide permiso de automatización la primera vez que Spooky abre Terminal o iTerm, o cuando abre por primera vez un repositorio de servidor en Rex. Si no lo permites, Spooky muestra :ui[error.terminal]. Para permitirlo más tarde, ve a **menú Apple › Ajustes del Sistema › Privacidad y seguridad › Automatización** y activa la app bajo Spooky.

### Otros terminales {#other-terminal}

Para usar un terminal que no está en la lista, elige :ui[settings.terminal.other] en el menú. Selecciona :ui[customTerminal.choose] en el menú :ui[customTerminal.application] para elegir la app y luego elige cómo la abre Spooky, por un lado para los repositorios locales y por otro para los de servidor:

| Opción | Qué hace |
|---|---|
| :ui[customTerminal.method.openDirectory] | Pasa la carpeta a la app, como si la soltaras sobre su icono. Solo para repositorios locales. |
| :ui[customTerminal.method.runProgram] | Ejecuta un programa con los argumentos que escribas. Al elegir la app, el programa pasa a ser el ejecutable de la propia app. |
| :ui[customTerminal.method.launchOnly] | Solo abre la app. |

En los argumentos, `{directory}` se convierte en la carpeta de este Mac, y `{command}` en el comando SSH que inicia sesión en el servidor y va a la carpeta. Cada uno se pasa como un argumento completo, aunque tenga espacios o comillas, así que no hace falta ponerlo entre comillas. Los argumentos se separan por los espacios. Para que un argumento lleve espacios, ponlo entre comillas simples o dobles.

Por ejemplo, Alacritty funciona con :ui[customTerminal.method.runProgram] en los dos lados:

- :ui[customTerminal.local] `--working-directory {directory}`
- :ui[customTerminal.remote] `-e /bin/sh -c {command}`

::screenshot[El diálogo Otro terminal configurado para Alacritty. Los repositorios locales y de servidor usan los dos Ejecutar el programa. El programa es el ejecutable dentro de Alacritty.app, y los argumentos son `--working-directory {directory}` y `-e /bin/sh -c {command}`. Los botones son para cancelar y guardar.]{name="settings-terminal-other" frame="dialog"}

Con :ui[customTerminal.method.launchOnly], :ui[action.openTerminal] muestra primero la ruta de la carpeta, o el comando SSH en un repositorio de servidor, con un botón para copiarlo. Abre el terminal desde ahí y pégalo.

Spooky guarda un solo terminal adicional. Para cambiarlo, vuelve a elegir :ui[settings.terminal.other].

## Finder {#finder}

- **Mostrar una carpeta**: :ui[action.revealFinder] muestra la carpeta del repositorio o un archivo en el Finder. En un repositorio de servidor, necesita una ubicación en este Mac. Consulta [Mostrar en el Finder](/guide/server/local-location/#show-in-finder).
- **Añadir repositorios**: arrastra carpetas de repositorios desde el Finder a la ventana Repositorios. Consulta [Añadir repositorios](/guide/repositories/manager/#add).
- **El Dock**: suelta una carpeta sobre el icono de Spooky para abrir el repositorio en el que está. Haz clic derecho en el icono para elegir un repositorio reciente, incluidos los repositorios de servidor. Consulta [Repositorios recientes y el Dock](/guide/repositories/navigation/#recent).
- **Temas**: abre un archivo `.spookytheme` en el Finder para añadir el tema. Consulta [Compartir temas](/guide/settings/appearance/#share-themes).

## Consulta también

- [General, actualizaciones y entorno](/guide/settings/general/)
- [Perfiles de usuario y configuración de Git](/guide/settings/identity/)
- [Ubicación en este Mac](/guide/server/local-location/)
- [Preparar SSH](/guide/server/prepare-ssh/)
