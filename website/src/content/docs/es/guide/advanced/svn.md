---
title: "Git y SVN"
description: "Clona un repositorio SVN en tu Mac, obtén revisiones, actualiza tu rama y publica commits de Git en SVN."
---

Spooky usa `git svn` para sincronizar un repositorio Git local con un repositorio SVN. Puedes clonar desde SVN o abrir una copia de trabajo de `git svn` en la [ventana de repositorios](/guide/repositories/manager/).

## Antes de empezar {#requirements}

Ejecuta `git svn --version` con el binario de Git seleccionado en :ui[app.name > settings.title > settings.gitConfig]. Si falla, instala `git-svn` y los enlaces de Perl para Subversion, o elige un binario que ya los incluya. Si el servidor requiere autenticación o aceptar un certificado, configúralo primero en el cliente SVN de tu Mac.

## Clonar un repositorio SVN {#clone}

En la ventana de repositorios, elige :ui[svn.clone] en el menú para añadir repositorios. Introduce la URL de SVN y una carpeta de destino vacía en tu Mac. La carpeta puede ser nueva.

::screenshot[Cuadro de clonación de SVN con la URL del repositorio, una carpeta de destino en este Mac y la estructura estándar seleccionada.]{name="svn-clone" frame="dialog"}

Elige una opción en :ui[svn.layout] y haz clic en :ui[clone.submit]. El progreso aparece en la lista de repositorios. Puedes cancelar o reintentar desde :ui[toolbar.clone].

- :ui[svn.layout.single] — Introduce la URL de la ruta de SVN que quieres seguir, por ejemplo, el `trunk` del proyecto.
- :ui[svn.layout.standard] — Introduce la URL del proyecto que contiene `trunk`, `branches` y `tags`.
- :ui[svn.layout.custom] — Introduce la URL del proyecto y rellena :ui[svn.trunk]. Rellena :ui[svn.branches] y :ui[svn.tags] si tu proyecto los usa.

## Obtener revisiones y actualizar {#sync}

Abre el menú del remoto en :ui[svn.remotes], en la barra lateral del repositorio. Despliega el remoto para ver sus referencias de seguimiento. Los remotos de Git aparecen por separado en :ui[svn.gitRemotes].

- :ui[svn.fetch] — Descarga las revisiones y actualiza las referencias de seguimiento de SVN. La rama actual sigue en el mismo punto.
- :ui[svn.update] — Obtiene las revisiones y reaplica la rama actual sobre SVN. Primero haz commit de los cambios locales o guárdalos en el stash. Si aparecen conflictos, usa la [vista de conflictos](/guide/work/conflicts/) para continuar o cancelar el rebase.

## Publicar commits {#publish}

Si la copia de trabajo está limpia y tienes una serie lineal de commits no vacíos, elige :ui[svn.publish]. Comprueba la URL de destino y la cantidad de commits antes de confirmar. Al publicar pueden cambiar los hashes de tus commits locales de Git.

::screenshot[La confirmación de publicación en SVN muestra la URL de trunk y pregunta si quieres publicar dos commits.]{name="svn-publish" frame="dialog"}

Si se interrumpe la publicación y aparece :ui[svn.verify] en el menú, úsalo antes de volver a publicar. En :ui[activity.title] puedes ver las revisiones de SVN confirmadas y cuántos commits quedan. Si la rama local aún incluye cambios ya publicados, actualízala desde SVN y vuelve a verificar.
