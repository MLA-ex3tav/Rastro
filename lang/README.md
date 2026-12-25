# Translate Rastro · Traducir Rastro

[Español más abajo](#español)

You don't need to install anything or know how to program: a language is one text file.

**Add a language**
1. Open [`plantilla.txt`](plantilla.txt) and copy everything.
2. In this folder, choose **Add file → Create new file** and name it with the language code: `it.txt`, `nl.txt`, `ja.txt`...
3. Paste, write the language's own name after `name =` (`name = Italiano`) and write each translation after `tr:`.
4. Choose **Propose new file** and open the pull request.

**Improve a language:** open its file, press the pencil, change the `tr:` lines and propose the change.

```text
# es: Copiar          <- Spanish, for context
en: Copy              <- don't change this line
tr: Copier            <- your translation
```

- Anything left empty is shown in English, so a partial translation is welcome.
- Keep `{total}`, `{name}` and other braces as they are. You can move them inside the sentence.
- Keep `\t`, `\n` and `\r`.
- The search filter words (`type`, `size`, `date`, `folders`, `photos`, `today`, `week`...) must be a single word.
- The lone `.` and `,` entries are the decimal and thousands separators.

A check runs on every pull request and tells you if a line needs fixing. Once merged, the language ships with the next version.

## Español

No hace falta instalar nada ni saber programar: un idioma es un archivo de texto.

**Añadir un idioma**
1. Abre [`plantilla.txt`](plantilla.txt) y cópiala entera.
2. En esta carpeta, pulsa **Add file → Create new file** y ponle de nombre el código del idioma: `it.txt`, `nl.txt`, `ja.txt`...
3. Pega, escribe el nombre del idioma en su idioma detrás de `name =` (`name = Italiano`) y cada traducción detrás de `tr:`.
4. Pulsa **Propose new file** y abre el pull request.

**Mejorar un idioma:** abre su archivo, pulsa el lápiz, cambia las líneas `tr:` y propón el cambio.

- Lo que quede vacío sale en inglés, así que se aceptan traducciones a medias.
- Deja `{total}`, `{name}` y las demás llaves como están. Puedes cambiarlas de sitio en la frase.
- Deja `\t`, `\n` y `\r`.
- Las palabras de los filtros (`type`, `size`, `date`, `folders`, `photos`, `today`, `week`...) tienen que ser una sola palabra.
- Las entradas `.` y `,` sueltas son el separador de decimales y el de miles.

Cada pull request se comprueba solo. Al aceptarlo, el idioma sale en la siguiente versión.
