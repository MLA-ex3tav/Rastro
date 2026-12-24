<img src="logo.png" width="128" alt="">

# Rastro

Explorador de archivos rápido para Windows. Rust y Win32, un solo `.exe` sin dependencias.

**[Descargar el instalador](https://github.com/MLA-ex3tav/Rastro/releases/latest/download/Rastro-Instalador.exe)**.
Se instala solo para tu usuario, sin permiso de administrador. El programa no está firmado: la primera vez Windows
puede avisar, y se continúa con «Más información» y «Ejecutar de todas formas».

    cargo run --release
    rastro.exe "D:\Fotos"      # abre esa carpeta

## Cómo funciona

- `window.rs`: la ventana, las pestañas y los dos lados, con los controles del propio Windows. Nunca espera al disco para listar o buscar.
- `style.rs`: colores, fuentes e iconos según el tema del sistema.
- `folder.rs`: lectura, orden e historial de carpetas. Cada disco se consulta aparte: uno dormido no retrasa a los demás.
- `shell.rs`: eliminar, renombrar y el menú contextual. Lo hace Windows, con su papelera y sus avisos.
- `copy.rs`: el motor de copia. Muchos archivos pequeños a la vez, los grandes sin pasar por la caché, y un diario en
  `%LOCALAPPDATA%\Rastro\Copias` para seguir donde iba. Al mover, los originales se quitan solo cuando todo está copiado.
- `copier.rs`: la ventana de copias, en un proceso aparte (`--copy`): sigue aunque cierres Rastro. Pone en cola lo que use
  el mismo disco. Mover dentro del mismo disco y las carpetas que piden permiso se dejan a Windows.
- `drop.rs`: soltar archivos sobre una lista. Con el botón derecho sale el menú de Windows.
- `measure.rs`: qué ocupa más y qué está repetido. Dos archivos son iguales solo si coincide su SHA-256.
- `rename.rs`: cambiar el nombre a varios de una vez. O cambian todos o ninguno, y se puede deshacer.
- `preview.rs`: panel de vista previa y vista grande, en su propio hilo. Para lo que Rastro no sabe leer usa los visores
  instalados: corren en otro proceso, y no se usan con archivos marcados como descargados de Internet.
- `office/`: Word, Excel, PowerPoint, CSV y el contenido de los ZIP, sin Office. No ejecuta macros ni sigue enlaces.
- `pdf.rs`: PDF con el motor de Windows, en un proceso aparte y con integridad baja.
- `document.rs`: reparte el texto en líneas y dibuja las páginas a cualquier zoom.
- `picture.rs`: fotos y miniaturas, con los códecs y extensiones de Windows.
- `app.rs`: hilos de lectura, vigilancia de la carpeta a la vista y búsqueda.
- `index.rs`: nombres en memoria, sin tildes ni mayúsculas. Se llena la primera vez que se busca.
- `feed.rs`: llena el índice. Sin permiso, recorre la carpeta personal.
- `reader.rs`: el mismo `.exe`, abierto como administrador al pulsar «Buscar en todos los discos», lee la MFT de los
  discos NTFS y sigue su diario de cambios (USN). Solo envía nombres por una tubería; no escribe en disco ni recibe órdenes.
- `install.rs` y `setup.rs`: el instalador es el mismo `.exe` con otro nombre. Se copia a `%LOCALAPPDATA%\Programs\Rastro`,
  crea los accesos, pregunta la primera vez si las carpetas se abren con Rastro y se quita desde «Aplicaciones instaladas». Sin ventanas: `--install --silent` y `--uninstall --silent`.
- `update.rs`: la copia instalada consulta GitHub al abrirse y mientras sigue abierta, como mucho una vez por hora. Si hay versión
  nueva sale un aviso con «Actualizar ahora»: la descarga, comprueba su SHA-256, la cambia y vuelve a abrir la carpeta.
  «Más tarde» lo calla un día; el botón «Actualizar Rastro» de la barra sigue ahí.
- `settings.rs`: los ajustes, con la versión y «Buscar actualizaciones». Se guardan en `HKCU\Software\Rastro`.
  «Abrir las carpetas con Rastro» cambia solo las claves de tu usuario, y al desmarcarlo o desinstalar deja lo que había.

## Publicar una versión

Cambia `version` en `Cargo.toml`, ejecuta `cargo build` para que `Cargo.lock` la recoja, haz commit y sube la etiqueta:

    git tag v0.2.0 && git push origin main v0.2.0

GitHub compila, prueba y publica el instalador. Las copias instaladas lo ofrecen solas.

## Atajos

Los del Explorador: Alt+flechas, Retroceso, F2, F5, Supr, Mayús+Supr, Ctrl+C/X/V/A, Ctrl+Mayús+N, Ctrl+N, Ctrl+L, Ctrl+F.
Espacio ve en grande lo elegido (flechas para pasar, rueda para ampliar, Esc para cerrar). En un documento la rueda y Av Pág
bajan, y Ctrl+rueda amplía; y Alt+P abre el panel de vista previa, que se ensancha arrastrando su borde.
Ctrl+T abre una pestaña, Ctrl+W la cierra y Ctrl+Tab pasa a la siguiente; el botón central abre una carpeta en otra.
Alt+S parte la ventana en dos y F6 cambia de lado. Con varios elegidos, F2 cambia todos los nombres.
«Ver qué ocupa espacio» y «Buscar duplicados» están en el clic derecho sobre el fondo de una carpeta.
Ctrl+Mayús+2 muestra miniaturas y Ctrl+Mayús+6 la lista. Ctrl+Mayús+C copia la ruta, Alt+Entrar abre las propiedades y Ctrl+, los ajustes.

## Comprobar

    cargo test
    RASTRO_BENCH='C:\Users' cargo test --release bench -- --ignored --nocapture

## Límites

- Win+E puede seguir abriendo el Explorador aunque Rastro abra las carpetas.
- Los documentos de Office se ven parecidos, no idénticos: faltan encabezados y pies, gráficos y SmartArt. Los `.doc`, `.xls` y
  `.ppt` antiguos necesitan Office instalado. De las hojas enormes se ven las primeras 2.000 filas y 100 columnas.
- Aunque Rastro abra las carpetas, el Explorador sigue detrás del escritorio, los cuadros de «Abrir» y «Guardar», «Mostrar en
  carpeta» de otros programas y las carpetas especiales, como la Papelera.
- Los GIF se ven quietos.
- Lo copiado con el motor propio no se puede deshacer con Ctrl+Z. En «Ajustes» se puede volver a la copia de Windows.
- Los duplicados de menos de 10 KB, los ocultos y los que solo están en la nube no se buscan.
- El permiso para buscar en todos los discos se pide en cada ventana. Un servicio de Windows lo evitaría.
- Con solo la carpeta personal, los archivos nuevos aparecen en la búsqueda al pulsar F5.
- Una ventana abierta en un disco USB puede impedir expulsarlo.
- Un archivo con varios enlaces físicos aparece en la búsqueda con un solo nombre.
