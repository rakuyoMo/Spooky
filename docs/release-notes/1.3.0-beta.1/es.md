### Novedades

- Spooky ya funciona en macOS 15 y versiones posteriores. Si la versión de Git de tu Mac es anterior a la 2.41, instala una más reciente para abrir repositorios
- Añade botones personalizados en **Integración**, en los ajustes. Elige un símbolo del sistema y escribe un script. Luego coloca el botón con **Visualización › Personalizar barra de herramientas…**. El script se ejecuta en tu Mac y recibe información del repositorio mediante variables de entorno
- Los scripts de los botones pueden enviar una notificación del sistema con **spooky notify** y mostrar un cuadro de diálogo en la ventana del repositorio con **spooky dialog**

### Mejoras

- Al añadir un repositorio en un servidor, puedes elegir un alias de host de tu configuración SSH, introducirlo a mano o abrir **Gestionar hosts SSH…** desde el mismo menú
- Spooky hace fetch de los remotos al abrir una vista de repositorio o cambiar a otra, incluso si el fetch periódico está desactivado. Puedes desactivar **Hacer fetch de los remotos al entrar en la vista del repositorio** en **General**, en los ajustes

### Correcciones

- Las rutas y los alias de host largos caben en el cuadro de clonación. **Clonar en** sigue mostrando la máquina seleccionada al cambiar la URL o la carpeta. También puedes elegir la carpeta y el destino al abrir el cuadro desde la zona donde se sueltan archivos en el gestor de repositorios
- Los nombres de usuario largos y los dominios de servidores autogestionados ya caben en el menú de cuentas de **Asociar remoto** y en las listas estrechas de pull requests o merge requests
