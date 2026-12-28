### Novedades

- La línea temporal de **Conversación** en pull requests y merge requests muestra ahora eventos de actividad como cambios de etiquetas, hitos, asignaciones, solicitudes de revisión, título, rama de destino y estado.
- Las pull requests y merge requests admiten ahora consultar y gestionar comentarios de revisión de código: en **Conversación**, las tarjetas muestran el fragmento de código, los números de línea y el estado de obsoleto o resuelto, permitiendo responder, editar y eliminar directamente; en **Cambios**, los archivos y bloques de diff con comentarios muestran el recuento y despliegan los hilos en línea.
- Las listas y cabeceras de detalle de pull requests y merge requests muestran ahora el estado de conflictos de fusión. Al crear una solicitud, al elegir las ramas de origen y destino se comprueban automáticamente los conflictos, se listan los archivos afectados y se detecta si ya existe una solicitud abierta para esas ramas para evitar duplicados.
- Se ha añadido la opción **Montar en este Mac** al clonar un repositorio en un servidor para montar la carpeta automáticamente al finalizar el clonado.

### Mejoras

- Renderizado Markdown renovado en descripciones y comentarios de pull requests y merge requests, con compatibilidad para listas de tareas, bloques desplegables, alertas, bloques de código con resaltado de sintaxis y copia en un clic, tablas, fórmulas matemáticas, índice de contenidos, emoji, notas al pie e imágenes.
- Se ha eliminado el separador interno en la barra de herramientas de las ventanas de repositorio y se han alineado los controles de forma compacta a la derecha en todas las disposiciones. Arrastrar los separadores de paneles ya no afecta a la barra de herramientas, y el campo de búsqueda se expande o contrae automáticamente según el espacio disponible. Las disposiciones predeterminadas guardadas se actualizan automáticamente y las personalizadas se conservan.
- El resaltado de sintaxis utiliza ahora un motor nativo integrado que acelera notablemente el coloreado de archivos y diffs grandes, mejora la velocidad y precisión al detectar el lenguaje en archivos sin extensión y cancela al instante las tareas obsoletas al cambiar de archivo.
- Los ajustes de la app y los datos de usuario (marcadores, perfiles de identidad, cuentas de alojamiento, botones personalizados de la barra de herramientas y más) se han migrado a archivos estructurados en ~/Library/Application Support/Spooky/, con bloqueo entre instancias, fusión segura y avisos de conflicto. Los cambios pendientes de guardar muestran un aviso para reintentar en **Repositorios** y en Ajustes, así como una confirmación antes de salir de la app.
- Si al eliminar una cuenta de alojamiento no se puede borrar de inmediato su token antiguo del llavero, puedes reintentar la limpieza desde **Cuentas e identidades**; si la migración de registros asociados tras renombrar un alias en **Hosts SSH** se interrumpe o entra en conflicto, Ajustes muestra su estado para reintentar o cancelar.
- Se ha mejorado la selección del equipo de destino en los diálogos de clonación y búsqueda de repositorios para actualizar la vista al instante al elegir un servidor por primera vez, y se ha dejado de recordar la última carpeta de clonación por servidor.
- Se han optimizado los binarios compilados y los recursos de iconos para reducir notablemente el tamaño de la app y del paquete de actualización.

### Correcciones

- Se ha corregido que el campo de búsqueda de la barra de herramientas comenzara a editarse de forma inesperada al alternar la barra lateral fija, así como el parpadeo de los iconos de la barra de herramientas al arrastrar separadores tras cambiar de barra lateral fija a flotante.
- Se han corregido errores al explorar carpetas remotas al clonar en un servidor cuando la conexión aún se estaba preparando o se había cerrado por inactividad, y se ha evitado que la vista de detalles en **Repositorios** lea prematuramente el resumen antes de que termine el clonado.
- Se han corregido condiciones de carrera durante la renovación automática de tokens OAuth de cuentas de alojamiento para evitar que se vuelvan a guardar credenciales de cuentas eliminadas o que respuestas antiguas sobrescriban tokens de un nuevo inicio de sesión.
- Se ha corregido un problema por el que abrir, guardar de vuelta y añadir al stage archivos con barras invertidas en el nombre desde herramientas de fusión externas podía resolver una ruta incorrecta.
