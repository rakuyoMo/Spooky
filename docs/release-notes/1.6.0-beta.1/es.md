### Mejoras

- Los repositorios de servidor ahora ejecutan comandos de Git en paralelo, transfieren archivos grandes en flujo continuo, cancelan operaciones y gestionan las solicitudes de contraseña, frase de contraseña y firma a través de una única sesión SSH. Ya no hace falta tener SFTP activado en el servidor, permitir el reenvío de sockets Unix ni configurar MaxSessions en 10 o más.
- Leer el estado de **Copia de trabajo**, cargar diffs grandes, resaltar las palabras modificadas y añadir al stage, quitar del stage o descartar las líneas seleccionadas es más rápido y consume menos memoria.
- En los repositorios locales, las solicitudes de Git para contraseñas, frases de contraseña de claves, firma de commits y editores ahora usan una herramienta nativa incluida en lugar del Perl del sistema. Cancelar un comando local de Git también termina sus procesos hijos.
