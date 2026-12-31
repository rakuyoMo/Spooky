### Novedades

- Se ha añadido **Nueva clave GPG…** al menú de clave de firma en **Configuración de Git**, **Perfiles de usuario** y los **Ajustes** del repositorio (accesible incluso cuando aún no hay claves; si falta GnuPG o su versión es antigua, se muestra deshabilitado con una descripción del motivo). El diálogo rellena automáticamente el nombre y el correo electrónico, admite una frase de contraseña opcional y permite elegir el algoritmo (**RSA 4096** o **Ed25519**) y la caducidad (**Nunca**, **1 año** o **2 años**). En repositorios de servidor, Spooky crea la clave en este Mac, la importa al servidor, configura su confianza y la aplica al repositorio, permitiendo reintentar directamente desde el paso fallido si ocurre algún error intermedio.

### Mejoras

- La barra lateral de las ventanas de repositorio ahora muestra **Ramas archivadas**, **Submódulos** y **Worktrees** solo cuando tienen elementos, manteniéndola más limpia cuando no se usan.
- Las listas de conjuntos de cambios con varios archivos en **Historial**, **Comparar revisiones** y **Stashes** ahora mantienen la posición de desplazamiento sin saltos al expandir, contraer o terminar de cargar diffs por encima de la vista, recuerdan la altura de las filas al desplazarse y priorizan la carga de los archivos visibles y cercanos (además de los expandidos o reintentados manualmente) para que los archivos fuera de pantalla no bloqueen los visibles.
- Se ha añadido una caché por sesión para los diffs de texto e imagen de solo lectura junto con un resaltado de sintaxis más rápido basado en objetos Git, haciendo que volver a consultar diffs en **Historial**, **Comparar revisiones**, **Stashes** y el historial de archivos sea mucho más rápido y fluido.
