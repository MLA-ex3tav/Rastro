# Política de privacidad de Rastro

Última actualización: 24 de diciembre de 2026

Rastro es un explorador de archivos para Windows. **No recoge datos personales, no tiene cuentas ni publicidad, no mide lo
que haces y no envía tus archivos, sus nombres ni tus búsquedas a ningún sitio.**

## Lo que lee

Para mostrar, buscar, copiar y previsualizar, Rastro lee tus carpetas y archivos en tu equipo. La lista de nombres que usa
para buscar se guarda solo en memoria. «Buscar en todos los discos» pide permiso de administrador para leer los nombres de
todos los discos NTFS; tampoco salen de tu equipo. «Entrar como administrador» pide permiso para leer una sola carpeta
protegida, hasta que cierras esa ventana, y no cambia nada en ella.

## Lo que guarda en tu equipo

- **Ajustes**, incluidas tus carpetas favoritas y, al actualizar, las pestañas abiertas, en el Registro de Windows
  (`HKCU\Software\Rastro`). Las pestañas se borran de ahí en cuanto se abre la versión nueva.
- **Copias y traslados**, con las rutas de los archivos, en `%LOCALAPPDATA%\Rastro\Copias`, para poder seguirlos o
  deshacerlos.
- **Lo que ocupan tus carpetas**, con sus rutas, en `%LOCALAPPDATA%\Rastro\Tamaños.txt`, para enseñarlo sin esperar. El resumen de cada disco va con los ajustes.
- **La lista de lo que no se pudo copiar**, si pides verla, en la carpeta temporal de Windows.

Al desinstalar se borran los ajustes, el registro de copias, los tamaños y esa lista. En versiones anteriores a la 0.4.2, el registro y la
lista pueden quedar: puedes borrarlos a mano.

Con la versión de la Microsoft Store, Windows no avisa a Rastro al desinstalarlo: los ajustes y esa carpeta se quedan en tu
equipo hasta que los borres. Si la usas para abrir las carpetas, guarda ahí una copia de sí misma que, cuando falta la
aplicación, devuelve las carpetas al Explorador y se borra.

## Conexión a Internet

La copia instalada desde GitHub consulta `github.com` para saber si hay una versión nueva y, si aceptas, la descarga. No se
envía información sobre ti ni sobre tus archivos; como en cualquier conexión, GitHub recibe tu dirección IP y la trata según
[su propia política](https://docs.github.com/es/site-policy/privacy-policies/github-general-privacy-statement). La búsqueda
automática se puede apagar en «Ajustes».

## Programas de Windows y de terceros

Para algunas vistas previas, menús y reproducción, Rastro usa componentes de Windows o de otros programas que tengas
instalados. Lo que hagan ellos se rige por sus propias políticas.

## Contacto

Preguntas o problemas: <https://github.com/MLA-ex3tav/Rastro/issues>. No incluyas datos personales: esa página es pública.

Si esta política cambia, se actualizará en esta misma página.
