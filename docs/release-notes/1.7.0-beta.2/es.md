### Novedades

- Se han añadido las acciones **Abrir en el navegador** y **Copiar URL** para pull requests y merge requests, disponibles mediante botones junto al número en la cabecera de detalle y en los menús contextuales de la lista y la cabecera de **Conversación**.

### Mejoras

- La línea temporal de **Conversación** en pull requests y merge requests muestra ahora marcas de tiempo absolutas con segundos en descripciones, comentarios, comentarios de revisión, eventos de actividad y commits. Las cabeceras de grupos de commits muestran siempre su fecha de calendario, las filas de eventos comparten el mismo fondo y separador que los grupos de commits, y los cambios de etiquetas fluyen en una sola línea para una jerarquía visual más clara.
- Se han reducido los redibujados innecesarios de la interfaz y los recálculos de resaltado al editar el asunto y cuerpo del commit o al agrupar actualizaciones en segundo plano, mejorando la fluidez al escribir.
- Al hacer commit, enmendar (amend) o continuar operaciones en curso de rebase, cherry-pick o revert, se comprueba entre la confirmación y la ejecución que HEAD, la operación activa y el contenido en el stage no hayan cambiado; si el estado varía, la operación se detiene y la vista se actualiza para evitar commits accidentales.

### Correcciones

- Se ha corregido que el texto aún sin confirmar del método de entrada (IME) se sobrescribiera por redibujados o actualizaciones en segundo plano en los editores de asunto y cuerpo de commit, comentarios de pull requests y merge requests, scripts de botones personalizados de la barra de herramientas y selectores de revisión.
- Se han corregido en las conversaciones de pull requests y merge requests los saltos de línea prematuros en listas y notas al pie de Markdown, las cabeceras de tabla estiradas o la última fila recortada, los fallos al cargar o reutilizar imágenes, el recorte de la hora en comentarios de revisión en ventanas estrechas y el desfase de día en commits cercanos a la medianoche.
- Se ha corregido que los bloques desplegables en conversaciones de pull requests y merge requests arrastraran un estado de expansión incorrecto al reutilizar filas durante el desplazamiento o al cambiar de solicitud, así como que no actualizaran la altura de la fila al expandirse o contraerse.
- Se ha corregido que la migración de alias en **Hosts SSH** y su limpieza al cancelar pudieran borrar antes de tiempo credenciales antiguas o dejar copias residuales ante conflictos o finalizaciones parciales, ofreciendo indicaciones más claras para continuar; también se ha corregido que los conflictos de asociación de remotos en repositorios con varios remotos afectaran a otros remotos o se descartaran en silencio durante el guardado en segundo plano y antes de salir de la app.
