<div align="center">

<img src="assets/readme/portada-es.svg" width="100%" alt="Rastro. Tus archivos, a toda velocidad.">

<a href="https://github.com/MLA-ex3tav/Rastro/releases/latest/download/Rastro-Instalador.exe"><img src="assets/readme/descargar-es.svg" height="48" alt="Descargar para Windows"></a>

[![Última versión](https://img.shields.io/github/v/release/MLA-ex3tav/Rastro?label=versi%C3%B3n&color=0084ff)](https://github.com/MLA-ex3tav/Rastro/releases/latest) [![Licencia MIT](https://img.shields.io/badge/licencia-MIT-0084ff)](LICENSE) ![Rust](https://img.shields.io/badge/Rust-Win32-0b2144?logo=rust)

[Página web](https://mla-ex3tav.github.io/Rastro/) · [English](README.md) · [Privacidad](PRIVACIDAD.md) · [Cómo traducir](lang/README.md)

<a href="https://mla-ex3tav.github.io/Rastro/media/promo.mp4"><img src="assets/readme/video-es.gif" width="100%" alt="Ver el video de Rastro: 35 segundos, con música"></a>

</div>

**Rastro es un explorador de archivos rápido para Windows.** Rust y Win32, un solo `.exe` sin dependencias.
Sin cuenta, sin anuncios y sin telemetría. Solo consulta GitHub para ver si hay una versión nueva.

## Míralo funcionar

![Rastro abre carpetas, enseña miniaturas, muestra la vista previa de archivos, busca y parte la ventana en dos](assets/demo.gif)

## Cuánto corre

<img src="assets/readme/carrera-es.svg" width="100%" alt="Abrir una ventana: Rastro 122 ms, Windows 738 ms. Copiar 1.000 archivos pequeños: 305 y 1.565 ms. Extraer un ZIP de 500 archivos: 185 y 958 ms.">

Copiar y extraer son la mediana de 15 pruebas. Abrir es la media de tres carpetas, con la mediana de 5 pruebas en cada una.

Son los casos en los que Rastro gana más. Copiar un solo archivo muy grande depende del disco, y ahí Windows puede ser algo
más rápido. Las mediciones salen de [`bench/`](bench), una app aparte. La web enseña las últimas,
de [`web/tasks.js`](web/tasks.js) y [`web/benchmark.js`](web/benchmark.js).

## Qué hace

<table>
<tr>
<td width="50%" valign="top">

### Busca mientras escribes

Los resultados cambian con cada tecla. Se afinan con [filtros](#filtrar-la-búsqueda) como `tipo:pdf fecha:semana` o `tipo:vídeos tamaño:>1gb`.

</td>
<td width="50%" valign="top">

### Mira dentro sin abrir nada

Fotos, vídeo, música, PDF, Word, Excel, PowerPoint, Markdown, EPUB, código, SVG, letras, Photoshop y el contenido de los comprimidos. Con <kbd>Espacio</kbd> se ve en grande.

</td>
</tr>
<tr>
<td width="50%" valign="top">

### Copias que siguen donde iban

Motor de copia propio, con cola y pausa. Si algo falla, continúa donde se quedó.

</td>
<td width="50%" valign="top">

### Pestañas y panel doble

<kbd>Ctrl</kbd> <kbd>T</kbd> abre una pestaña y <kbd>Alt</kbd> <kbd>S</kbd> parte la ventana en dos. <kbd>F2</kbd> cambia varios nombres a la vez y <kbd>Ctrl</kbd> <kbd>Z</kbd> deshace.

</td>
</tr>
<tr>
<td width="50%" valign="top">

### Nunca espera al disco

Listar y buscar van en segundo plano: un disco dormido no congela la ventana.

</td>
<td width="50%" valign="top">

### Herramientas de disco

Mira qué ocupa espacio, busca duplicados, limpia temporales y desinstala programas.

</td>
</tr>
</table>

## Instalar

[Descarga el instalador](https://github.com/MLA-ex3tav/Rastro/releases/latest/download/Rastro-Instalador.exe) y ábrelo. Se instala solo para tu usuario, sin permiso de administrador.

> [!NOTE]
> El programa no está firmado: la primera vez Windows puede avisar, y se continúa con «Más información» y
> «Ejecutar de todas formas».

Para compilarlo desde el código:

    cargo run --release
    rastro.exe "D:\Fotos"      # abre esa carpeta

## Atajos

Los del Explorador: Alt+flechas, Retroceso, F2, F5, Supr, Mayús+Supr, Ctrl+C/X/V/A, Ctrl+Mayús+N, Ctrl+N, Ctrl+L, Ctrl+F.
Espacio ve en grande lo elegido (flechas para pasar, rueda para ampliar, Esc para cerrar). En un documento la rueda y Av Pág
bajan, y Ctrl+rueda amplía; y Alt+P abre el panel de vista previa, que se ensancha arrastrando su borde.
Arrastrar desde un hueco, o desde una fila fuera de su nombre, elige varios con un recuadro; con Ctrl cambia lo ya elegido y con Mayús añade.
Tras pulsar en un vídeo o una canción: Espacio para y sigue, ←/→ saltan 5 segundos, ↑/↓ o la rueda cambian el volumen, M silencia,
F lo agranda y Esc vuelve a la lista.
Ctrl+T abre una pestaña, Ctrl+W la cierra y Ctrl+Tab pasa a la siguiente; el botón central abre una carpeta en otra.
Alt+S parte la ventana en dos y F6 cambia de lado. Con varios elegidos, F2 cambia todos los nombres.
El clic derecho abre un menú propio, sin esperar a otros programas. Lo que ellos añaden está en «Más opciones de Windows…» o con Mayús+clic derecho.
En el clic derecho están «Extraer aquí», «Comprimir en ZIP» y «Añadir a favoritos», que fija la carpeta en el panel de la izquierda.
«Extraer en…» pregunta la carpeta con una ventana propia: Entrar abre, Retroceso sube, Ctrl+Entrar acepta y la carpeta nueva pide su nombre.
Al abrirse sin una carpeta concreta, Rastro empieza en «Este equipo». Al actualizarse conserva las pestañas abiertas.
«Ver qué ocupa espacio» y «Buscar duplicados» están en el clic derecho sobre una carpeta o su fondo.
«Limpiar el disco» y «Desinstalar programas» están en ese mismo menú del fondo, y en el del disco de Windows.
Ctrl+Z deshace lo último hecho en esa ventana: copiar, mover, eliminar, cambiar nombres, crear carpetas, extraer y comprimir.
Ctrl+Mayús+2 muestra miniaturas y Ctrl+Mayús+6 la lista. Ctrl+Mayús+C copia la ruta, Alt+Entrar abre las propiedades y Ctrl+, los ajustes.

## Filtrar la búsqueda

El embudo del cuadro de búsqueda escribe los filtros por ti. También se pueden teclear, solos o con palabras:

    tipo:vídeos tamaño:>1gb
    informe tipo:pdf fecha:semana

`tipo:` admite carpetas, fotos, vídeos, música, documentos, comprimidos, programas o una extensión. `tamaño:` lleva `>` o `<` y
una cantidad, y `fecha:` admite hoy, ayer, semana, mes y año. También se entienden en inglés: `type:videos size:>1gb date:week`. Por tamaño salen primero los más grandes, y por fecha los más nuevos.

## Límites

- «Limpiar el disco» no toca lo que pide permiso de administrador, como los restos de Windows Update, ni «Desinstalar programas» enseña las apps
  de la Store: para eso cada ventana tiene un botón que abre la de Windows.
- Win+E puede seguir abriendo el Explorador aunque Rastro abra las carpetas.
- Los documentos de Office se ven parecidos, no idénticos. Los `.doc`, `.xls` y
  `.ppt` antiguos necesitan Office instalado. De las hojas enormes se ven las primeras 20.000 filas y 256 columnas.
- Aunque Rastro abra las carpetas, el Explorador sigue detrás del escritorio, los cuadros de «Abrir» y «Guardar», «Mostrar en
  carpeta» de otros programas y las carpetas especiales. La Papelera se abre en Rastro desde Rastro; el icono del escritorio abre la de Windows.
- El volumen igualado no mide los OGG y Opus, ni sube una canción muy baja con el volumen ya al máximo.
- Los GIF se ven quietos. Un vídeo solo se reproduce si Windows tiene su códec.
- Los archivos comprimidos con contraseña no se extraen, ni los RAR y 7z partidos en varios. De los TAR no se extraen los enlaces.
- Si se corta una extracción o una compresión, al reanudarla empieza de nuevo.
- Ctrl+Z no recupera un archivo que se sustituyó ni lo eliminado para siempre, y solo deshace lo hecho en esa ventana
  desde que se abrió. Tampoco lo que se hace desde el menú de Windows. No hay rehacer.
- Buscar por tamaño o fecha pregunta al disco: en uno mecánico puede tardar. Los resultados van saliendo, y se ponen al día con F5.
- Los duplicados de menos de 10 KB, los ocultos y los que solo están en la nube no se buscan.
- El permiso para buscar en todos los discos se pide en cada ventana. Un servicio de Windows lo evitaría.
- Donde se entra como administrador solo se mira y se copia, con Ctrl+C y Ctrl+V dentro de la misma ventana. El permiso dura hasta cerrarla.
- Con solo la carpeta personal, los archivos nuevos aparecen en la búsqueda al pulsar F5.
- Una ventana abierta en un disco USB puede impedir expulsarlo.
- Un archivo con varios enlaces físicos aparece en la búsqueda con un solo nombre.

## Cómo funciona

<details>
<summary>Qué hace cada archivo del código</summary>

- `window.rs`: la ventana, las pestañas y los dos lados, con los controles del propio Windows. Nunca espera al disco para listar o buscar.
- `standby.rs`: la copia instalada deja un Rastro hecho y sin enseñar («Dejar una ventana preparada» en Ajustes), y la siguiente
  apertura solo le pasa la carpeta.
- `window/sweep.rs`: el recuadro para elegir varios arrastrando.
- `window/peek.rs`: abre solo el panel de vista previa al elegir algo que se puede ver, también una carpeta.
- `lang/`: los demás idiomas, un archivo de texto cada uno ([cómo traducir](lang/README.md)). Para añadir uno: copiar `lang/plantilla.txt` a `lang/fr.txt`
  (el código del idioma), poner su nombre y traducir las líneas `tr:`. No hay que tocar código. `cargo test` pone al día
  la plantilla y los idiomas cuando cambian los textos.
- `lang.rs`: español o inglés, el que vaya antes en los idiomas de Windows (si no está ninguno, inglés). Cada texto lleva los
  dos juntos: `t!("Copiar", "Copy")`. En «Ajustes», «Idioma» permite elegir uno fijo.
- `style.rs`: colores, fuentes e iconos según el tema del sistema.
- `folder.rs`: lectura, orden e historial de carpetas. Cada disco se consulta aparte: uno dormido no retrasa a los demás.
- `guard.rs`: entrar en una carpeta protegida. El mismo `.exe`, abierto como administrador al pulsar «Entrar como administrador»,
  lista y lee solo dentro de esa carpeta, sin cambiarle los permisos. No sabe escribir: lo que se copia lo guarda Rastro con los tuyos.
- `shell.rs`: el menú contextual y lo demás que hace Windows.
- `undo.rs`: eliminar, restaurar, mover y renombrar, apuntando qué pasó de verdad para deshacerlo. Al deshacer no se destruye
  nada: lo que sobra va a la papelera, y lo que ya estaba no se toca.
- `copy.rs`: el motor de copia. Muchos archivos pequeños a la vez, los muy grandes de un disco mecánico sin pasar por la caché, y un diario en
  `%LOCALAPPDATA%\Rastro\Copias` para seguir donde iba. Al mover, los originales se quitan solo cuando todo está copiado.
- `copier.rs`: la ventana de copias, en un proceso aparte (`--copy`): sigue aunque cierres Rastro. Pone en cola lo que use
  el mismo disco. Mover dentro del mismo disco y las carpetas que piden permiso se dejan a Windows.
- `copy/pack.rs`: extraer y comprimir en ZIP, en la misma ventana y cola. Trabaja aparte y solo al acabar pone el nombre: nunca
  sustituye nada. Revisa cada nombre para que nada salga de su carpeta, y lo que vino de Internet conserva esa marca.
- `drop.rs`: soltar archivos sobre una lista. Con el botón derecho sale el menú de Windows.
- `measure.rs`: qué ocupa más y qué está repetido. Dos archivos son iguales solo si coincide su SHA-256.
- `disk.rs` y `disk/view.rs`: las propiedades de un disco y qué lo llena. Una sola pasada; enseña al momento lo de la vez anterior.
- `disk/load.rs`: las propiedades de una carpeta o de varias cosas elegidas, en esa misma ventana. Las de un solo archivo son las de Windows.
- `trash.rs`: la papelera y el borrado definitivo. Cada cosa va a la papelera de una vez, con la ficha que usa Windows para devolverla.
  Si algo está abierto dice en qué programa. A Windows solo le quedan las carpetas del sistema, lo que pide permiso y lo que está solo en la nube.
- `progress.rs`: la ventana de avance de los borrados, en su propio hilo: Cancelar responde aunque el disco no.
- `rename.rs`: cambiar el nombre a varios de una vez. O cambian todos o ninguno, y se puede deshacer.
- `preview.rs`: panel de vista previa y vista grande, en su propio hilo. Para lo que Rastro no sabe leer usa los visores
  instalados: corren en otro proceso, y no se usan con archivos marcados como descargados de Internet.
- `office/`: Word, Excel, PowerPoint, CSV y el contenido de los ZIP, sin Office. No ejecuta macros ni sigue enlaces.
- `office/chart.rs` y `office/shapes.rs`: los gráficos y las formas de los documentos.
- `canvas.rs` y `grid.rs`: pintan los documentos y las hojas con Direct2D; solo lo que se ve.
- `preview/code.rs` y `syntax.rs`: el visor de código, con colores, números de línea y selección.
- `office/prose.rs`: Markdown, EPUB, FB2 y LibreOffice (ODT, ODS, ODP).
- `vector.rs`: SVG y muestras de letra (TTF, OTF), en un proceso aparte. Un SVG no puede leer otros archivos ni salir a Internet.
- `raster.rs`: Photoshop, TGA, QOI, PPM y HDR. De Photoshop se ve la imagen final, sin capas.
- `archive.rs`: lee ZIP, RAR, 7z, TAR, GZ, ISO y CAB con la biblioteca de Windows (`archiveint.dll`), en un proceso aparte y sin permisos.
- `archive/fast.rs`: extrae RAR y 7z con lectores propios y varios hilos, en ese mismo proceso. Lo que se salga de lo normal lo lee la de Windows.
- `chores.rs`: la ventana de limpiar el disco y la de desinstalar programas.
- `picker.rs`: la ventana de elegir una carpeta, en lugar de la de Windows.
- `chores/clean.rs`: borra solo de una lista cerrada de carpetas de temporales y cachés, sin seguir enlaces. No limpia un programa que esté abierto.
- `chores/programs.rs`: la lista de programas del registro. Los quita su propio desinstalador, y lo que deje va a la papelera solo si se confirma.
- `media.rs`: vídeo y música con el reproductor de Windows. Nada suena hasta pulsar; al acabar una canción sigue la siguiente de la carpeta.
- `loudness.rs`: mide cuánto suena cada canción (ITU-R BS.1770) para ponerlas todas igual de altas, sin tocar el archivo.
- `preview/deck.rs`: los mandos: línea del tiempo, volumen, saltos, velocidad y repetir.
- `mount.rs`: monta y desmonta ISO, IMG y VHD, expulsa unidades y crea imágenes ISO.
- `pdf.rs`: PDF con el motor de Windows, en un proceso aparte y con integridad baja.
- `document.rs`: reparte el texto en líneas y dibuja las páginas a cualquier zoom.
- `picture.rs`: fotos y miniaturas, con los códecs y extensiones de Windows.
- `app.rs`: hilos de lectura, vigilancia de la carpeta a la vista y búsqueda.
- `index.rs`: nombres en memoria, sin tildes ni mayúsculas. Se llena la primera vez que se busca.
- `filter.rs`: los filtros de la búsqueda, `tipo:`, `tamaño:` y `fecha:`.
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

</details>

## Comprobar

    cargo test
    RASTRO_BENCH='C:\Users' cargo test --release bench -- --ignored --nocapture
    .\scripts\perf-bot.ps1 -Fast -Big                                  # copiar y extraer 10.000, leer 100.000
    cargo run --release --manifest-path bench/Cargo.toml                # las mediciones de la web, con el PC bloqueado
    cargo run --release --manifest-path bench/Cargo.toml -- --grande <ruta a rastro.exe>   # abrir carpetas de hasta 100.000

`bench/` es una app aparte que no va en el instalador. Mide abrir, copiar y extraer con las dos últimas versiones publicadas; con
`-- nueva.exe anterior.exe`, solo abrir. Mientras mide bloquea teclado y ratón (Esc dos segundos cancela), dice cuánto falta, pone un fondo liso y espera a que
el procesador descanse. Al acabar enseña los tiempos. Tras publicar una versión, mide y pulsa «Subir a la web»: solo sube si
son de la última publicada, y no toca tu rama ni lo que tengas a medias.

## Publicar una versión

La versión es la fecha y la hora, `año.mesdía.horaminuto`: la `26.1229.845` es del 29/12/2026 a las 08:45.

    .\scripts\publicar.ps1 -Ensayo    # qué número tocaría y qué commits llevaría, sin cambiar nada
    .\scripts\publicar.ps1            # hace el commit y la etiqueta, solo en este PC
    .\scripts\publicar.ps1 -Subir     # la sube y se publica

GitHub compila, prueba y publica el instalador. Las copias instaladas lo ofrecen solas.

## Licencia

[MIT](LICENSE)
