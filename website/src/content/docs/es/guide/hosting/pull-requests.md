---
title: "Pull requests y merge requests"
description: "Consulta, crea y comenta pull requests en GitHub y merge requests en GitLab, haz checkout de ellas, fusiónalas y ciérralas."
---

Spooky muestra las pull requests de GitHub y las merge requests de GitLab del remoto de un repositorio. Puedes leerlas y comentarlas, ver su estado de CI/CD, hacer checkout de ellas, fusionarlas y crear otras nuevas, sin salir de la ventana del repositorio.

Hace falta una [cuenta de alojamiento](/guide/hosting/accounts/) para el remoto. Cuando el remoto está en GitLab, la barra lateral, los menús y los diálogos dicen merge request en lugar de pull request.

::screenshot[La vista Merge requests de un repositorio cuyo remoto está en GitLab. La lista muestra solicitudes abiertas, fusionadas y cerradas, y un borrador. Cada fila tiene un icono de estado delante del título, después el número, el autor, la fecha, las ramas y las etiquetas, y a la derecha un icono con el estado de CI/CD. Add a units toggle está seleccionada. Su conversación, a la derecha, muestra sus etiquetas con el botón Añadir, la descripción, un commit y tres comentarios.]{name="hosting-requests" frame="window" markers="31.5,9 39,9 20.3,46.8 43.5,40 63.7,9"}

1. El remoto cuyas solicitudes se muestran
2. El botón de filtro, que cambia entre :ui[pullRequests.filter.open] y :ui[pullRequests.filter.all]
3. El icono del estado de una solicitud
4. El icono de su estado de CI/CD
5. Las vistas de la solicitud seleccionada. Consulta [Leer una solicitud](#details).

## Abrir la lista {#list}

Haz clic en :ui[pr.title] en la barra lateral, o selecciona :ui[menu.view > pr.show.menu] (<kbd>⌘4</kbd>).

Elige un remoto en el menú de la parte superior de la lista. Cada fila muestra:

- Un icono de su estado y, después, el título. El icono es verde en una solicitud abierta, gris en un borrador, rojo en una cerrada y morado en una fusionada. Deja el puntero sobre él para ver el nombre del estado.
- El número, el autor y cuándo se abrió
- La rama de origen y la rama a la que va. En una solicitud desde un fork, la rama de origen va con su proyecto.
- Sus etiquetas, cada una con su color. Deja el puntero sobre una etiqueta para ver su descripción. Las etiquetas que no caben en una línea no se muestran.
- A la derecha, un icono de advertencia si una solicitud abierta tiene conflictos de fusión, y un icono con su [estado de CI/CD](#checks) cuando lo tiene

Desplázate hasta el final para cargar más. Para volver a leer la lista, haz clic en :ui[action.refresh] o pulsa <kbd>⌘R</kbd>.

Al principio la lista solo muestra las solicitudes abiertas. Para ver también las cerradas y las fusionadas, haz clic en el botón de filtro de la parte superior de la lista y elige :ui[pullRequests.filter.all]. Las solicitudes cerradas y las fusionadas no se pueden fusionar ni cerrar. La próxima vez que abras la ventana, la lista vuelve a :ui[pullRequests.filter.open].

Si la lista no se puede cargar, dice por qué. Las solicitudes que ya había cargado siguen debajo. Cuando el token de la cuenta se rechaza o le falta un ámbito, puedes hacer clic en :ui[accounts.reauthenticate] ahí mismo.

Cuando la lista no sabe qué cuenta usar, consulta [Qué cuenta usa un remoto](/guide/hosting/accounts/#remotes).

## Leer una solicitud {#details}

Selecciona una solicitud para verla a la derecha. Si está abierta, la barra superior indica si tiene conflictos de fusión. Arriba puedes cambiar entre cuatro vistas:

- :ui[pullRequests.conversation]: el título y el estado, las etiquetas, la descripción, los comentarios, los eventos de actividad y los commits agrupados por día, del más antiguo al más reciente.
- :ui[pullRequests.commits]: los commits de la solicitud. Haz clic en un commit para seleccionarlo, o haz doble clic para abrirlo. La barra de encima muestra los colaboradores y cuántos commits hay.
- :ui[pullRequests.changeset]: lo que cambia la solicitud, comparado con el punto en el que se separó su rama de origen.
- :ui[pullRequests.checks]: las comprobaciones de la solicitud o los jobs de su pipeline. Consulta [Estado de CI/CD](#checks).

Haz clic en los botones junto al número en la parte superior de los detalles para abrir la solicitud en tu navegador predeterminado o copiar su enlace web. También puedes hacer clic derecho en la solicitud en la lista o en la cabecera de la conversación y seleccionar :ui[pullRequests.openInBrowser] o :ui[pullRequests.copyURL].

Los archivos de :ui[pullRequests.changeset] funcionan igual que al [comparar dos revisiones](/guide/history/commit-details/#compare). Los archivos y bloques de cambios con comentarios de revisión de código muestran el número de comentarios y despliegan sus hilos en línea.

Cuando los commits de la solicitud ya están en tu repositorio, puedes usar el campo de búsqueda de la barra de herramientas para buscar en sus commits bajo :ui[compare.commits] o filtrar los archivos cambiados bajo :ui[history.changeset]. Al escribir, cambia automáticamente a la pestaña correspondiente. Al hacer doble clic en un commit se abren sus detalles a página completa, donde se muestra el mensaje completo con su cuerpo y la búsqueda de la barra de herramientas conserva solo :ui[history.changeset].

En la conversación, haz doble clic en un commit o pulsa <kbd>Retorno</kbd> para abrirlo. Haz clic derecho en un commit para copiar su hash. Haz clic en un enlace del texto para abrirlo.

:ui[pullRequests.commits] y :ui[pullRequests.changeset] necesitan que los commits de la solicitud estén en tu repositorio. Si aún no están, haz clic en :ui[pullRequests.fetch]. Spooky los trae del remoto sin cambiar tus ramas.

GitLab deja de conservar los commits de una merge request 14 días después de que se cierre o se fusione. A partir de entonces, :ui[pullRequests.fetch] ya no puede traerlos, y Spooky avisa de que los commits ya no están disponibles. Solo te afecta si los commits aún no están en tu repositorio.

## Estado de CI/CD {#checks}

:ui[pullRequests.checks] muestra cómo va el último commit de la solicitud:

- **GitHub**: las comprobaciones y los estados de commit de ese commit
- **GitLab**: los jobs del último pipeline de la solicitud

Arriba está el estado general, y debajo cada comprobación o job con el suyo. Mientras haya algo pendiente o en ejecución, Spooky mantiene la vista al día por sí solo.

En la lista, el icono de la fila de una solicitud es su estado general. Deja el puntero sobre él para ver el nombre del estado. Una solicitud sin comprobaciones ni pipeline no tiene icono.

Haz clic en el triángulo a la izquierda de una fila para ver los pasos o el registro debajo. Vuelve a hacer clic para plegarla.

- **GitHub**: Los jobs de GitHub Actions en cola o en ejecución muestran sus pasos y cuánto duran. Si la fila está desplegada, pasa al registro completo al terminar y se pliega si se omite el job.
- **GitLab**: se puede desplegar cualquier job del pipeline. Mientras un job está en ejecución, su registro se actualiza junto con el estado.

Si una comprobación o un job tiene un enlace, usa :ui[pullRequests.checks.openInBrowser] a la derecha de la fila o en su menú contextual. El mismo botón en el panel de pasos abre el registro en directo en GitHub.

El registro no muestra las marcas de tiempo ni los códigos de color. Puedes seleccionar y copiar el texto.

::screenshot[Vista de CI/CD de una pull request de GitHub. El job unit tests está en ejecución y desplegado. Sus pasos muestran su estado y el tiempo transcurrido. Un botón abre el registro en directo en el navegador.]{name="hosting-checks-running" frame="closeup"}

::screenshot[La vista CI/CD de una merge request cuyo pipeline ha fallado. Los jobs install, typecheck y lint se han superado. El job unit tests ha fallado, y su registro aparece debajo de su fila. El registro termina con la prueba que ha fallado y el error que detuvo el job. El job preview se ha omitido.]{name="hosting-checks" frame="closeup"}

## Crear una solicitud {#create}

La rama de origen ya tiene que estar en un remoto. Haz antes push de ella, y después haz una de estas cosas:

- Haz clic en el botón de añadir de la parte superior de la lista.
- Selecciona :ui[menu.repository > pr.create.menu] (<kbd>⌃⌘P</kbd>).
- Haz clic derecho en una rama de la barra lateral y selecciona :ui[pr.forBranch.create]{1="feature/units-toggle"} en el menú. Si la rama ya tiene una solicitud abierta, el ítem es :ui[pr.forBranch.show]{1="feature/units-toggle"}.

En el diálogo:

1. Junto a :ui[pullRequests.source] y :ui[pullRequests.target], elige un remoto y una rama de ese remoto. El origen empieza siendo la rama en la que hiciste clic derecho o la rama actual, y el destino, la rama predeterminada del remoto. Solo aparecen los remotos de la misma instancia que la cuenta. Un origen en otro proyecto crea una solicitud desde un fork.
2. El título empieza siendo el nombre de la rama de origen. La descripción es opcional.
3. Haz clic en :ui[pr.create.submit].

El origen y el destino no pueden ser la misma rama.

Al elegir las ramas de origen y destino, Spooky comprueba automáticamente si la fusión genera conflictos y muestra los archivos afectados. Si ya existe una solicitud abierta entre esas ramas, el diálogo avisa e impide crear un duplicado.

## Comentar {#discuss}

Para añadir un comentario, haz clic en :ui[pullRequests.addComment] al final de la conversación, o pulsa <kbd>⌘S</kbd>.

Además de comentarios y commits, la línea temporal muestra cambios de etiquetas, hitos, asignaciones, título, rama de destino y estado, junto con tarjetas de revisión de código. Cada tarjeta incluye el fragmento de código, los números de línea y el estado de obsoleto o resuelto, y permite responder, editar o eliminar directamente.

Las descripciones y comentarios admiten la sintaxis Markdown de GitHub y GitLab, incluidas listas de tareas, bloques desplegables, alertas, bloques de código con resaltado de sintaxis, tablas, fórmulas matemáticas, emoji, notas al pie e imágenes.

Para mencionar a alguien en un comentario, escribe `@`. Spooky muestra las personas que participan en la solicitud y los miembros del proyecto, y reduce la lista a medida que sigues escribiendo un nombre de usuario o un nombre. Pulsa <kbd>↑</kbd> o <kbd>↓</kbd> para elegir a alguien, <kbd>Retorno</kbd> para insertar su nombre de usuario y <kbd>Esc</kbd> para cerrar la lista.

::screenshot[Un comentario nuevo que empieza por @. La lista de debajo muestra a sam, jonas, alex, mina, priya y leo, cada uno con sus iniciales y su nombre completo. sam está seleccionado.]{name="hosting-mention" frame="closeup"}

En tus propios comentarios, usa :ui[pullRequests.comment.edit] y :ui[pullRequests.comment.delete] en el comentario, o haz clic derecho en él. Hacer doble clic en tu comentario también lo abre para editarlo. Eliminar un comentario no se puede deshacer.

En GitLab, también puedes responder a cualquier comentario con :ui[pullRequests.comment.reply]. La respuesta entra en la misma discusión en GitLab.

En tu propia solicitud, también puedes:

- Cambiar el título: haz clic en :ui[pullRequests.edit] junto al título, o haz clic derecho en la cabecera y selecciona :ui[pullRequests.editTitle.menu] en el menú.
- Cambiar la descripción: haz clic en :ui[pullRequests.edit] junto a ella, o haz clic derecho en ella y selecciona :ui[pullRequests.editDescription.menu] en el menú.
- Cambiar el título, la descripción y la rama de destino: haz doble clic en la solicitud en la lista, o haz clic derecho en ella y selecciona :ui[pr.edit.menu]{1="#12"} en el menú. El origen y el proyecto de destino se quedan como están.

::screenshot[El diálogo para editar el título de una merge request, con el icono de la app, el encabezado y la descripción. El campo del título contiene Add metric/imperial units toggle, y abajo a la derecha están los botones Cancelar y Guardar cambios.]{name="hosting-edit-title" frame="dialog"}

## Editar las etiquetas {#labels}

Las etiquetas de una solicitud están en :ui[pullRequests.conversation], debajo del título.

- Para quitar una etiqueta, haz clic en la × que hay tras su nombre.
- Para añadir una etiqueta, haz clic en :ui[pullRequests.labels.add] y elige una de las etiquetas del proyecto. Escribe en el campo de arriba para filtrarlas.
- Para crear una etiqueta, haz clic en :ui[pullRequests.labels.add] y luego en :ui[pullRequests.labels.new]. Escribe un nombre, elige un color y haz clic en :ui[pullRequests.createLabel.title]. Spooky crea la etiqueta en el proyecto y la añade a la solicitud.

::screenshot[Las etiquetas de una solicitud, enhancement y ui, cada una con una × tras su nombre, y después el botón Añadir. Debajo está abierta la lista de las demás etiquetas del proyecto, con el campo Filtrar etiquetas arriba y Nueva etiqueta… abajo.]{name="hosting-labels" frame="closeup"}

La lista muestra el cambio enseguida. Si tu cuenta no tiene permiso para cambiar las etiquetas, Spooky muestra la respuesta del servicio y las etiquetas se quedan como están.

## Hacer checkout de una solicitud {#checkout}

Para trabajar con el código de una solicitud, haz clic en :ui[pullRequests.checkout] en la parte inferior de los detalles, o haz clic derecho en la solicitud y selecciona :ui[pr.checkout.menu]{1="#12"} en el menú.

Introduce un nombre para la rama local y haz clic en :ui[pullRequests.checkout]. El nombre empieza siendo el de la rama de origen. En una solicitud desde un fork, es `pullrequests/<author>/<branch>`.

Spooky trae primero los commits de la solicitud, y después hace checkout de la rama:

- Si una rama local con ese nombre ya apunta a ellos, Spooky hace checkout de ella.
- Si apunta a otro sitio, el diálogo lo indica. Elige otro nombre.
- En los demás casos, Spooky crea la rama. En una solicitud del mismo proyecto, la rama sigue a la rama de origen del remoto, siempre que esté en el mismo commit.

Cuando tienes cambios en archivos con seguimiento, Spooky pregunta si quieres guardarlos antes en un stash. Consulta [Stash automático](/guide/work/stash/#auto-stash).

El checkout no está disponible cuando la rama local que sigue a la rama de origen tiene commits de los que no has hecho push. Tampoco está disponible cuando esa rama es la rama actual y ya está en el commit de la solicitud.

De una merge request cuyos commits GitLab ya no conserva solo puedes hacer checkout si los commits ya están en tu repositorio.

## Fusionar una solicitud {#merge}

Haz clic en :ui[pullRequests.merge] en la parte inferior de los detalles. La fusión se hace en el servicio de alojamiento. No se puede deshacer.

- **GitHub**: elige un :ui[pullRequests.mergeType] entre los que permite el repositorio: :ui[pullRequests.method.merge], :ui[pullRequests.method.rebase] o :ui[pullRequests.method.squash]. Spooky elige el que usaste la última vez.
- **GitLab**: el diálogo muestra la :ui[pullRequests.mergeStrategy] del proyecto. Selecciona :ui[pullRequests.squash] para hacer squash. La opción no aparece cuando el proyecto no permite el squash. Se queda activada cuando el proyecto lo exige.

:ui[pullRequests.deleteBranch] elimina la rama de origen en el servicio. Empieza con el valor del ajuste del proyecto.

Si la solicitud no se puede fusionar, el diálogo dice por qué. Por ejemplo, es un borrador, tiene conflictos, tu cuenta no tiene permiso para fusionar, o el servicio todavía lo está comprobando.

Después de la fusión, Spooky hace fetch del remoto para poner al día sus ramas.

## Cerrar una solicitud {#close}

Haz clic en :ui[pullRequests.close] en la parte inferior de los detalles, y confirma. Para volver a abrirla, ve al servicio de alojamiento.

:::note[Repositorios de servidor]
La lista, el estado de CI/CD y todo lo que haces en el servicio salen de tu Mac. Traer los commits de una solicitud, hacer checkout de ella y el fetch posterior a una fusión se ejecutan en el servidor. También las comparaciones de :ui[pullRequests.commits] y :ui[pullRequests.changeset].
:::

Cada solicitud enviada al servicio aparece en la página :ui[activity.service] de la ventana :ui[activity.title]. Las actualizaciones automáticas del estado de CI/CD no aparecen ahí.

## Consulta también

- [Cuentas de alojamiento](/guide/hosting/accounts/)
- [Ramas](/guide/branches/branches/)
- [Revisión de ramas](/guide/branches/review/)
