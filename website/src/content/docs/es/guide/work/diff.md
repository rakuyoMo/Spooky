---
title: "Revisar y añadir cambios al stage"
description: "Lee los cambios de un archivo, ajusta cómo se muestran los diffs y añade cambios al stage o descártalos por archivo, por fragmento o por línea."
---

Selecciona un archivo en la copia de trabajo, y la columna derecha muestra su diff: lo que ha cambiado, línea a línea. Desde ahí puedes añadir al stage solo las partes que corresponden al próximo commit y desechar el resto.

## Leer un diff {#read}

Un diff se divide en fragmentos. Un fragmento es un grupo de líneas modificadas con unas pocas líneas sin cambios alrededor. Su línea de cabecera indica dónde está el fragmento en el archivo.

- Las líneas añadidas son verdes, y las eliminadas, rojas. Las dos columnas de números de línea corresponden a la versión antigua y a la nueva del archivo. En la vista :ui[diff.view.sideBySide], cada lado tiene solo sus propios números de línea, junto al centro.
- Cuando un archivo tiene cambios dentro y fuera del stage, cambia entre ellos con :ui[working.unstaged] y :ui[working.staged] en la parte superior de la columna. Un lado sin cambios aparece atenuado.
- La barra que hay bajo el diff muestra el número de fragmentos y cuántas líneas se han añadido y eliminado.
- Para una imagen — incluida una guardada con [Git LFS](/guide/advanced/lfs/#images) — el diff muestra la imagen antigua y la nueva. :ui[diff.twoUp] las pone una junto a otra. :ui[diff.oneUp] muestra una cada vez, y cambias entre :ui[diff.old] y :ui[diff.new]. Si un objeto LFS aún no se ha descargado, Spooky muestra :ui[diff.imageLFSUnavailable].

::screenshot[Un diff de imagen en modo En paralelo que muestra la versión anterior y la nueva de una imagen WebP sobre un fondo de cuadrícula, con las dimensiones en píxeles y el tamaño bajo cada imagen y los botones En paralelo y De una en una abajo.]{name="diff-image" frame="closeup"}

Un diff muy grande puede volver lenta la ventana, así que Spooky pregunta antes: :ui[working.largeDiff] Haz clic en :ui[working.showDiff] para verlo. El límite de tamaño es :ui[working.diffThreshold] en :ui[app.name > settings.title] › :ui[settings.general]. El valor predeterminado es de 20.000 kB. Consulta [Historial y diffs](/guide/settings/general/#history).

## Vista unificada o lado a lado {#views}

Spooky muestra un diff en una de dos vistas:

- :ui[diff.view.unified] pone las líneas antiguas y las nuevas en una sola columna: en cada cambio, primero las eliminadas y después las añadidas. Es el valor predeterminado.
- :ui[diff.view.sideBySide] pone la versión antigua a la izquierda y la nueva a la derecha. Cada lado sigue de arriba abajo, sin líneas en blanco intercaladas.

::screenshot[Un diff en una sola columna, con las líneas eliminadas en rojo y, debajo, las añadidas en verde.]{name="diff-unified" frame="closeup"}

::screenshot[El mismo diff en dos columnas, con la versión antigua a la izquierda y la nueva a la derecha. Las líneas modificadas son azules, unidas por una banda en el centro, con cada palabra cambiada resaltada dentro de su línea. La clase añadida es verde, con una línea fina a la izquierda.]{name="diff-side-by-side" frame="closeup"}

En la vista :ui[diff.view.sideBySide]:

- Un cambio es rojo cuando solo elimina líneas, verde cuando solo añade líneas y azul cuando tiene líneas en los dos lados.
- Una banda en el centro une los dos lados de cada cambio. Donde un lado no tiene líneas, una línea fina del mismo color marca el sitio.
- En un cambio azul, las palabras cambiadas se marcan con colores intensos: rojo para lo eliminado, verde para lo añadido y azul para lo modificado. El resto queda más claro. Si nada del grupo se mantuvo igual, no se marcan palabras. En la imagen, `Number(windSpeed)` cambia a `numeric(line, "wind speed", windSpeed)`. El azul sigue las palabras modificadas al pasar a líneas visuales.
- Los dos lados se desplazan juntos, con una sola barra de desplazamiento. Dentro de un cambio, el lado más corto se detiene y espera al otro, y los dos se alinean a cerca de un tercio desde arriba.
- No hay líneas de cabecera de fragmento. Entre dos fragmentos, las líneas sin cambios se pliegan en una sola fila atravesada por una línea ondulada, como :ui[diff.unchangedLines]{1="12"}. Haz clic en ella para mostrar esas líneas en su sitio.

Para cambiar, elige una vista en :ui[menu.view > diff.viewMenu]. También puedes abrir :ui[app.name > settings.title] › :ui[settings.text] y hacer clic en una imagen de la fila :ui[text.diffView], o usar `spooky diff-view` desde el script de un [botón de la barra de herramientas](/guide/settings/integration/#toolbar-buttons).

La vista se aplica en todas partes: en todos los repositorios, en la copia de trabajo y en el historial. Dos diffs se muestran siempre en la vista :ui[diff.view.unified]:

- El conjunto de cambios de un commit de fusión, mientras :ui[history.mergeDiff] esté en :ui[history.mergeDiff.mergedFilePaths]. Consulta [El conjunto de cambios](/guide/history/commit-details/#changeset).
- La previsualización de :ui[app.name > settings.title] › :ui[settings.themes]

## Opciones del diff {#options}

La barra que hay bajo el diff tiene las opciones que cambias más a menudo:

- En su extremo izquierdo hay dos botones. Deja el puntero sobre ellos para ver sus nombres.
  - :ui[diff.ignoreWhitespace] deja fuera los cambios que solo afectan a espacios y tabulaciones. Si no ha cambiado nada más en el archivo, el diff dice :ui[diff.onlyWhitespace]
  - :ui[diff.showEntireFile] muestra el archivo entero con los cambios en su sitio. Solo se aplica al diff que estás viendo.
- En su extremo derecho, :ui[diff.context] define cuántas líneas sin cambios aparecen alrededor de cada cambio. El valor predeterminado es 3. También puedes elegirlo en :ui[menu.view > diff.contextMenu].

Los ajustes de espacios en blanco y de contexto se aplican en todas partes: en todos los repositorios, en la copia de trabajo y en el historial.

Hay más opciones en :ui[app.name > settings.title] › :ui[settings.text]:

| Ajuste | Qué hace |
|---|---|
| :ui[text.diffView] | Muestra los diffs en una columna o en dos. Consulta [Vista unificada o lado a lado](#views). |
| :ui[text.enableSyntaxColoring] | Colorea el código según su lenguaje. Activado de forma predeterminada. |
| :ui[text.syntaxColoringInDiffs] | Usa también los colores de sintaxis en los diffs. Activado de forma predeterminada. |
| :ui[text.showInvisibles] | Muestra los espacios, tabulaciones y finales de línea como símbolos |
| :ui[text.tabWidth] | El ancho de una tabulación, en espacios |

[Texto](/guide/settings/appearance/#text) explica más sobre estos ajustes. Los colores vienen del tema. Consulta [Temas](/guide/settings/appearance/#themes).

## Añadir archivos enteros al stage {#stage-file}

Añadir al stage es elegir los cambios que entran en el próximo commit. Para añadir archivos enteros al stage, haz una de estas cosas:

- Marca la casilla que hay delante del archivo. Si el archivo está seleccionado, se añaden al stage todos los archivos seleccionados.
- Selecciona archivos y pulsa <kbd>Espacio</kbd>. Si un archivo seleccionado tiene cambios fuera del stage, la barra espaciadora lo añade al stage. Si no, lo quita.
- Haz clic en :ui[working.stageAll] sobre la lista, o selecciona :ui[workspace.title > working.stageAllMenu] (<kbd>⇧⌘E</kbd>).

Para quitar del stage, desmarca la casilla, pulsa <kbd>Espacio</kbd> otra vez o selecciona :ui[workspace.title > working.unstageAllMenu] (<kbd>⌥⇧⌘E</kbd>). Cuando todo está en el stage, el botón :ui[working.stageAll] se convierte en :ui[working.unstageAll]. Mientras solo algunos cambios estén en el stage, mantén pulsada <kbd>⌥</kbd> para cambiarlo.

## Añadir fragmentos al stage {#chunks}

Cada fragmento tiene botones en el extremo derecho de su línea de cabecera:

- En el lado :ui[working.unstaged]: :ui[working.discardChunk] y :ui[working.stageChunk]
- En el lado :ui[working.staged]: :ui[working.unstageChunk]

El fragmento pasa al otro lado al instante. El resto del archivo se queda donde estaba.

La vista :ui[diff.view.sideBySide] no tiene cabeceras de fragmento. En su lugar, cada cambio tiene iconos junto al número de su primera línea:

- En el lado :ui[working.unstaged]: » a la izquierda descarta el cambio, y + a la derecha lo añade al stage.
- En el lado :ui[working.staged]: − a la derecha lo quita del stage. A la izquierda no hay icono.

Mantén el puntero sobre un icono para ver lo que hace, por ejemplo :ui[working.stageGroup]. Un icono que no se puede usar aparece atenuado.

## Añadir líneas al stage {#lines}

Cuando un fragmento mezcla cambios para commits distintos, añade al stage solo algunas de sus líneas.

1. Haz clic en el número de línea de una línea modificada para seleccionarla. Vuelve a hacer clic para anular la selección.
2. Para seleccionar más líneas, haz clic también en sus números. Arrastra sobre los números de línea para seleccionar una serie de líneas, o mantén pulsada <kbd>⇧</kbd> y haz clic para seleccionar todas las líneas intermedias.
3. Haz clic en :ui[working.stageLines] en la cabecera del fragmento.

::screenshot[Un fragmento del diff de src/readings.ts. Hay cinco líneas seleccionadas por sus números de línea, y la cabecera del fragmento muestra los botones Descartar líneas y Añadir líneas al stage.]{name="staging" frame="closeup"}

Solo se pueden seleccionar líneas modificadas. Cada fragmento tiene su propia selección, y sus botones actúan sobre las líneas seleccionadas en él. En el lado :ui[working.staged], el botón es :ui[working.unstageLines].

En la vista :ui[diff.view.sideBySide], haz clic en los números de línea de la columna izquierda para las líneas eliminadas y en los de la derecha para las añadidas. Algunas cosas cambian:

- Al arrastrar, solo se seleccionan líneas de la columna donde empiezas.
- Un clic con <kbd>⇧</kbd> pulsada selecciona las líneas intermedias de una sola columna cuando los dos clics están en ella. Si están en columnas distintas, selecciona las intermedias de las dos.
- No hay botones de fragmento. Los iconos de un cambio actúan sobre las líneas seleccionadas en él, y su nombre cambia en consecuencia, por ejemplo a :ui[working.stageLines]. Si no hay nada seleccionado en el cambio, actúan sobre el cambio entero.

## Descartar cambios {#discard}

Descartar desecha los cambios que no quieres conservar.

- **Un archivo**: haz clic derecho en él y selecciona :ui[working.discard.menu] en el menú, o selecciona :ui[workspace.title > working.discardMenu] (<kbd>⇧⌘⌫</kbd>).
- **Todo**: selecciona :ui[workspace.title > working.discardAllMenu] en la barra de menús.
- **Un fragmento o algunas líneas**: haz clic en :ui[working.discardChunk] o :ui[working.discardLines] en la cabecera del fragmento. En la vista :ui[diff.view.sideBySide], haz clic en » junto a un cambio.

Con los archivos, Spooky pregunta antes. Los archivos con seguimiento vuelven a como estaban en el último commit, incluidos los cambios del stage. Los archivos nuevos van a la papelera. Haz clic en :ui[working.discard] o :ui[working.discardAll.submit] para continuar.

Con los fragmentos y las líneas, Spooky pregunta :ui[working.discardContent.title] Marca :ui[dialog.doNotAskAgain] para saltarte la pregunta la próxima vez. Para recuperarla, activa :ui[settings.warnDiscardingChunks] en :ui[app.name > settings.title] › :ui[settings.general]. Consulta [Confirmaciones](/guide/settings/general/#confirmations).

:::caution
Los cambios descartados no están en ningún commit. La única forma de recuperarlos es :ui[menu.edit > menu.undo] (<kbd>⌘Z</kbd>), y solo hasta que el repositorio vuelva a cambiar. Los archivos nuevos se recuperan de la papelera mientras sigan allí.
:::

:::note[Repositorios de servidor]
Descartar sobrescribe los archivos del servidor. Los archivos nuevos van a la papelera del servidor. Si el servidor no tiene papelera, se eliminan definitivamente. La pregunta tiene :ui[dialog.doNotAskAgain]. Para recuperarla, activa :ui[settings.warnDiscardingOnServer] en :ui[settings.general].
:::

## Comparar en otra app {#external}

Para ver un cambio en una app de comparación, como FileMerge o Kaleidoscope:

- Deja el puntero sobre el nombre del archivo en la parte superior de la columna derecha y haz clic en :ui[externalTool.action.diffTool]. Compara el lado que estás viendo.
- O haz clic derecho en el archivo y elige en el submenú :ui[externalTool.compare]: :ui[externalTool.compare.workingTreeToBase], :ui[externalTool.compare.workingTreeToIndex] o :ui[externalTool.compare.indexToBase].

La primera vez, Spooky pregunta qué app usar. Para cambiarla más adelante, usa :ui[externalTool.diffTool] en :ui[app.name > settings.title] › :ui[settings.gitConfig]. Spooky funciona con Araxis Merge, BBEdit, Beyond Compare, DeltaWalker, FileMerge, Kaleidoscope, P4Merge, TextMate y Visual Studio Code. Consulta [Herramientas de comparación y de fusión](/guide/settings/integration/#diff-merge-tools).

:::note[Repositorios de servidor]
La app de comparación recibe copias de los archivos en una carpeta temporal de tu Mac. La carpeta se elimina cuando cierras el repositorio.
:::

## Consulta también

- [Copia de trabajo](/guide/work/working-copy/)
- [Hacer commit de los cambios](/guide/work/commit/)
- [Deshacer y recuperar](/guide/work/undo/)
