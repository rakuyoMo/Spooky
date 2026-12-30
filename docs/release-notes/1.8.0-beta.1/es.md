### Novedades

- Spooky ahora es compatible de forma nativa con Mac con procesador Intel (x86_64), además de Mac con chip de Apple (arm64). Cada versión ofrece paquetes independientes de arquitectura única para arm64 y x86_64, y las actualizaciones automáticas siguen automáticamente el canal correspondiente a la arquitectura de tu Mac.
- La barra lateral de las ventanas de repositorio detecta ahora automáticamente los repositorios Git anidados dentro del árbol de trabajo actual (tanto en repositorios locales como en servidores, excluyendo los submódulos registrados y los worktrees) y los muestra en **Repositorios anidados** con soporte para el filtrado de la barra lateral. Al hacer clic se muestran sus detalles de solo lectura (nombre, ruta, revisión actual y rama), al hacer doble clic se abre en la ventana actual y el menú contextual permite abrirlo en la ventana actual, en una pestaña nueva o en una ventana nueva, además de **Mostrar repositorio anidado en el Finder**, **Copiar ruta** y **Abrir en el terminal**.

### Correcciones

- Se ha corregido un cierre inesperado o el bloqueo de solicitudes de escritura que podía producirse al desconectar, cancelar o cerrar una conexión SSH remota cuando un flujo de salida en segundo plano permanecía abierto tras expirar el tiempo de espera de cierre.
