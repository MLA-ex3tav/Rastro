<img src="logo.png" width="128" alt="">

# Rastro

Explorador de archivos rápido para Windows. Rust y Win32, un solo `.exe` sin dependencias.

**[Descargar el instalador](https://github.com/MLA-ex3tav/Rastro/releases/latest/download/Rastro-Instalador.exe)**.
Se instala solo para tu usuario, sin permiso de administrador. El programa no está firmado: la primera vez Windows
puede avisar, y se continúa con «Más información» y «Ejecutar de todas formas».

    cargo run --release
    rastro.exe "D:\Fotos"      # abre esa carpeta

## Cómo funciona

- `window.rs`: la ventana, con los controles del propio Windows. Nunca espera al disco para listar o buscar.
- `style.rs`: colores, fuentes e iconos según el tema del sistema.
- `folder.rs`: lectura, orden e historial de carpetas. Cada disco se consulta aparte: uno dormido no retrasa a los demás.
- `shell.rs`: copiar, pegar, eliminar, renombrar y el menú contextual. Lo hace Windows, con su papelera y sus avisos.
- `preview.rs`: panel de vista previa y vista grande, en su propio hilo. Los visores instalados (PDF, Office) corren en otro
  proceso, y no se usan con archivos marcados como descargados de Internet.
- `picture.rs`: fotos y miniaturas, con los códecs y extensiones de Windows.
- `app.rs`: hilos de lectura, vigilancia de la carpeta a la vista y búsqueda.
- `index.rs`: nombres en memoria, sin tildes ni mayúsculas. Se llena la primera vez que se busca.
- `feed.rs`: llena el índice. Sin permiso, recorre la carpeta personal.
- `reader.rs`: el mismo `.exe`, abierto como administrador al pulsar «Buscar en todos los discos», lee la MFT de los
  discos NTFS y sigue su diario de cambios (USN). Solo envía nombres por una tubería; no escribe en disco ni recibe órdenes.
- `install.rs` y `setup.rs`: el instalador es el mismo `.exe` con otro nombre. Se copia a `%LOCALAPPDATA%\Programs\Rastro`,
  crea los accesos y se quita desde «Aplicaciones instaladas». Sin ventanas: `--install --silent` y `--uninstall --silent`.
- `update.rs`: la copia instalada consulta GitHub como mucho cada 6 horas. Si hay versión nueva aparece «Actualizar Rastro»;
  al pulsarlo la descarga, comprueba su SHA-256, la cambia y vuelve a abrir la carpeta.

## Publicar una versión

Cambia `version` en `Cargo.toml`, ejecuta `cargo build` para que `Cargo.lock` la recoja, haz commit y sube la etiqueta:

    git tag v0.2.0 && git push origin main v0.2.0

GitHub compila, prueba y publica el instalador. Las copias instaladas lo ofrecen solas.

## Atajos

Los del Explorador: Alt+flechas, Retroceso, F2, F5, Supr, Mayús+Supr, Ctrl+C/X/V/A, Ctrl+Mayús+N, Ctrl+N, Ctrl+L, Ctrl+F.
Espacio ve en grande lo elegido (flechas para pasar, rueda para ampliar, Esc para cerrar) y Alt+P abre el panel de vista previa.
Ctrl+Mayús+2 muestra miniaturas y Ctrl+Mayús+6 la lista. Ctrl+Mayús+C copia la ruta y Alt+Entrar abre las propiedades.

## Comprobar

    cargo test
    RASTRO_BENCH='C:\Users' cargo test --release bench -- --ignored --nocapture

## Límites

- Sin pestañas. Los GIF se ven quietos. Se puede arrastrar hacia fuera, pero no soltar dentro.
- El permiso para buscar en todos los discos se pide en cada ventana. Un servicio de Windows lo evitaría.
- Con solo la carpeta personal, los archivos nuevos aparecen en la búsqueda al pulsar F5.
- Una ventana abierta en un disco USB puede impedir expulsarlo.
- Un archivo con varios enlaces físicos aparece en la búsqueda con un solo nombre.
