### Novedades

- Se ha añadido **Otro terminal…** al menú de terminal en los ajustes de **General** para configurar una app de terminal fuera de la lista integrada y usarla con **Abrir en el terminal**. Puedes elegir por separado cómo abrir repositorios locales y de servidor; **Ejecutar el programa** admite plantillas de argumentos con comillas, y **Solo abrir la app** muestra antes la ruta o el comando SSH para copiarlo.
- La **Revisión de ramas** muestra ahora tanto las ramas locales como las ramas remotas de origin. Puedes elegir la base de comparación de cualquiera de los dos grupos y revisar las ramas remotas directamente.
- La búsqueda de la barra de herramientas en la **Revisión de ramas** usa ahora **Nombre de la rama** de forma predeterminada para filtrar de forma aproximada las ramas locales y las ramas remotas de origin. Con una sola rama seleccionada, puedes seguir cambiando en el menú para buscar sus commits o **Cambios**.
- En las comparaciones de ramas, pull requests y merge requests, puedes buscar commits y filtrar los **Cambios** por nombre de archivo o ruta. Las sugerencias de búsqueda se basan en la comparación actual.

### Mejoras

- Los repositorios de servidor ahora ejecutan comandos de Git en paralelo, transfieren archivos grandes en flujo continuo, cancelan operaciones y gestionan las solicitudes de contraseña, frase de contraseña y firma a través de una única sesión SSH. Ya no hace falta tener SFTP activado en el servidor, permitir el reenvío de sockets Unix ni configurar MaxSessions en 10 o más.
- Al crear una pull request o merge request desde una rama con un único commit propio respecto a la rama de destino, Spooky rellena automáticamente el título y la descripción con ese commit y conserva lo que ya hayas editado.
- Al fusionar una pull request o merge request, la opción **Eliminar la rama tras fusionar** se preselecciona según el ajuste predeterminado del repositorio y si es posible eliminar la rama de origen (comprobando la rama predeterminada, la protección de ramas y tus permisos).
- La vista de detalles de un commit a página completa muestra ahora todo su mensaje, incluido el cuerpo, y la búsqueda de la barra de herramientas permite filtrar los **Cambios**.
- Se ha acelerado la apertura de repositorios locales, la lectura del estado de **Copia de trabajo**, la carga de diffs grandes, el resaltado de palabras modificadas, la carga paginada del historial y añadir al stage, quitar del stage o descartar líneas, con menor consumo de memoria en diffs e historiales grandes.
- Se ha acelerado la carga de muchas ramas y referencias, la exploración de carpetas locales, la búsqueda de repositorios locales, el manejo de submódulos y diffs de Git LFS, la reescritura del historial y deshacer operaciones, así como la carga de listas de pull requests o merge requests y los registros de comprobaciones de CI/CD.
- Las solicitudes locales de contraseña, frase de contraseña de claves, firma de commits y editores, junto con la exploración de carpetas locales, la búsqueda de repositorios, la exportación de revisiones, la verificación de firmas de commits y etiquetas y el rebase interactivo, ahora se ejecutan con implementaciones nativas integradas en lugar de depender de Perl, tar o find del sistema. Cancelar un comando local de Git también termina sus procesos hijos.

### Correcciones

- Se ha corregido una excepción que podía producirse en el separador de la barra de herramientas al redimensionar una ventana de repositorio entre la disposición normal y la estrecha.
- Se ha corregido un problema por el que la barra lateral se contraía inesperadamente y sobrescribía el ancho compartido de los paneles al volver a **Repositorios** desde la pantalla de repositorio no encontrado o al salir de la vista de un repositorio.
- Se ha corregido un divisor residual en la barra de herramientas tras alternar la barra lateral fija, y se ha evitado que al contraerla el foco del teclado pase al campo de búsqueda de la barra de herramientas.
- Se ha corregido un desplazamiento horizontal de la cabecera (icono y título) cuando un cuadro de diálogo aparece por primera vez.
- Se ha corregido un problema por el que los menús desplegables daban tirones o dejaban estelas al elegir una opción que abre un selector de archivos, un cuadro de diálogo o la ventana de ajustes.
- Se ha corregido un problema que impedía seleccionar y gestionar de forma independiente varias entradas de **Stashes** que comparten el mismo hash de commit.
- Se ha corregido un problema por el que el historial, las estadísticas de cambios y los diffs en caché podían seguir mostrando resultados obsoletos tras cambios en .gitattributes, la configuración de Git o los límites de un clon superficial dentro de la misma sesión.
