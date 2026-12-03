### Novedades

- Spooky ya funciona en macOS 15 y versiones posteriores. Si la versión de Git de tu Mac es anterior a la 2.41, instala una más reciente para abrir repositorios
- Añade botones personalizados en **Integración**, en los ajustes. Elige un símbolo del sistema y escribe un script. Luego coloca el botón con **Visualización › Personalizar barra de herramientas…**. El script se ejecuta en tu Mac y recibe información del repositorio mediante variables de entorno
- Los scripts de los botones pueden enviar una notificación del sistema con **spooky notify** y mostrar un cuadro de diálogo en la ventana del repositorio con **spooky dialog**

### Mejoras

- Al añadir un repositorio en un servidor, puedes elegir un alias de host de tu configuración SSH, introducirlo a mano o abrir **Gestionar hosts SSH…** desde el mismo menú
- Spooky hace fetch de los remotos al abrir una vista de repositorio o cambiar a otra, incluso si el fetch periódico está desactivado. Puedes desactivar **Hacer fetch de los remotos al entrar en la vista del repositorio** en **General**, en los ajustes. Al desactivar la opción también se cancela cualquier fetch que esté esperando a que se abra el repositorio

### Correcciones

- Las rutas y los alias de host largos caben en el cuadro de clonación. **Clonar en** sigue mostrando la máquina seleccionada al cambiar la URL o la carpeta. También puedes elegir la carpeta y el destino al abrir el cuadro desde la zona donde se sueltan archivos en el gestor de repositorios
- Los nombres de usuario largos y los dominios de servidores autogestionados ya caben en el menú de cuentas de **Asociar remoto** y en las listas estrechas de pull requests o merge requests
- Se ha restaurado el aspecto nativo de Liquid Glass en macOS 26 y versiones posteriores
- En macOS 27, al hacer clic en una rama de la barra lateral del repositorio, la rama vuelve a resaltarse y se abre su historial
- En macOS 15, los iconos de la barra de herramientas del repositorio y del panel **Personalizar barra de herramientas…** tienen ahora un tamaño uniforme
- Los tokens de acceso de las cuentas de GitHub autorizadas en el navegador se renuevan automáticamente antes de caducar, lo que reduce la frecuencia con la que tienes que volver a iniciar sesión. Al volver a iniciar sesión o eliminar una cuenta, se descarta el resultado de cualquier renovación en curso
- Al cambiar el nombre de un alias de host SSH de una sola letra, se conservan la ubicación de montaje, el modo de lista de la copia de trabajo y el estado de la barra lateral de los repositorios correspondientes
- Al cerrar una ventana de repositorio se liberan los recursos del repositorio que utilizaba esa ventana

