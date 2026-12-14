### Novedades

- La vista **Lado a lado** muestra las versiones anterior y nueva del texto con desplazamiento sincronizado. Las bandas conectan los cambios relacionados y se resaltan las palabras modificadas. Haz clic en una fila contraída para mostrar las líneas sin cambios. Cambia entre **Unificada** y **Lado a lado** desde **Visualización** › **Vista del diff**.
- Previsualiza las dos versiones de las imágenes gestionadas con Git LFS desde la copia de trabajo o el historial de commits. Spooky indica si queda alguna imagen por descargar.
- En la disposición normal, la barra lateral puede ser **Fija** o **Flotante**. La barra flotante se abre sobre el contenido principal y conserva el ancho de este. Puedes mostrarla u ocultarla desde la barra de herramientas o el menú **Visualización**.
- Los scripts de los botones personalizados pueden cambiar la vista del diff y el modo de la barra lateral, mostrarla u ocultarla y consultar el estado de cada ajuste.
- Edita el título de tus propias pull requests y merge requests desde la cabecera de la conversación.
- Selecciona Rex en los ajustes de **General** para abrir repositorios locales o de servidor con **Abrir en el terminal**. Para abrir repositorios de servidor se necesita Rex 0.1.0-preview.28 o posterior.

### Mejoras

- En la vista lado a lado, los iconos junto a los números de línea permiten añadir al stage, quitar del stage o descartar un cambio completo o las líneas seleccionadas.
- Personaliza el color **Modificado** de la vista lado a lado en **Temas**.
- En **Cambios**, dentro de **Revisión de ramas**, puedes expandir o contraer los diffs de todos los archivos a la vez.
- El gestor de repositorios tiene zonas separadas para soltar carpetas y URL de clonación. También puedes crear o buscar un repositorio local en la misma pantalla.
- La descarga ocupa menos. Los símbolos de depuración para diagnosticar cierres inesperados están disponibles por separado en GitHub Releases.

### Correcciones

- Las líneas del diff seleccionadas con Mayús y clic siguen seleccionadas al arrastrar inmediatamente después.
- Spooky ya no se cierra de forma inesperada cuando un comando de Git cierra su entrada antes de tiempo.
- Si falla el montaje con SSHFS, se captura el mensaje de error completo.
