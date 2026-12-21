### Novedades

- Se ha añadido **Otro terminal…** al menú de terminal en los ajustes de **General** para configurar una app de terminal fuera de la lista integrada y usarla con **Abrir en el terminal**. Puedes elegir por separado cómo abrir repositorios locales y de servidor; **Ejecutar el programa** admite plantillas de argumentos con comillas, y **Solo abrir la app** muestra antes la ruta o el comando SSH para copiarlo.
- La búsqueda de la barra de herramientas en la **Revisión de ramas** usa ahora **Nombre de la rama** de forma predeterminada para filtrar de forma aproximada las ramas locales y las ramas remotas de origin. Con una sola rama seleccionada, puedes seguir cambiando en el menú para buscar sus commits o **Cambios**.

### Mejoras

- Al crear una pull request o merge request desde una rama con un único commit propio respecto a la rama de destino, Spooky rellena automáticamente el título y la descripción con ese commit y conserva lo que ya hayas editado.
- Al fusionar una pull request o merge request, la opción **Eliminar la rama tras fusionar** se preselecciona según el ajuste predeterminado del repositorio y si es posible eliminar la rama de origen (comprobando la rama predeterminada, la protección de ramas y tus permisos).
- Se ha reducido el consumo de memoria al cargar historiales grandes y se ha acelerado la carga de muchas ramas y referencias, la exploración de carpetas locales, la búsqueda de repositorios locales, el manejo de submódulos y diffs de Git LFS, la reescritura del historial y deshacer operaciones, así como la carga de listas de pull requests o merge requests y los registros de comprobaciones de CI/CD.
- La exploración local de carpetas y búsqueda de repositorios, la exportación de revisiones, la verificación de firmas de commits y etiquetas, y el rebase interactivo ahora se ejecutan con implementaciones nativas integradas en lugar de depender de Perl, tar o find del sistema.

### Correcciones

- En los detalles de un commit a página completa, la tarjeta de información izquierda ya no ocupa demasiada altura con mensajes cortos, manteniendo el desplazamiento con límite de altura para cuerpos largos.
- Se ha corregido una excepción que podía producirse en el separador de la barra de herramientas al redimensionar una ventana de repositorio entre la disposición normal y la estrecha.
- Se ha corregido un problema por el que la barra lateral se contraía inesperadamente y sobrescribía el ancho compartido de los paneles al volver a **Repositorios** desde la pantalla de repositorio no encontrado o al salir de la vista de un repositorio.
