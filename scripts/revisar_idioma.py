"""Revisa un pull request de traducciones: comenta, pone una etiqueta y nunca lo acepta.

Lo que manda quien propone se lee como texto, por la API. No se ejecuta nada suyo.
"""
import json
import os
import re
import subprocess
import sys
import tempfile
import unicodedata
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MARK = "<!-- rastro-idiomas -->"
FILE = re.compile(r"lang/([a-z]{2,3}(?:-[A-Za-z]{2,4})?)\.txt")
# Las palabras que se escriben en la búsqueda: las de `filter::MENU`.
FILTERS = set("type size date folders photos videos music documents archives programs today yesterday week month year".split())
LINK = re.compile(r"(?:https?://|www\.)\S+|\b[\w-]+\.(?:com|net|org|io|ru|cn|xyz|app|ly|me)\b", re.I)
VALID = ("idioma: válido", "0e8a16")
BROKEN = ("idioma: hay que corregir", "d93f0b")
BY_HAND = ("revisar a mano", "fbca04")


def parse(text):
    """El nombre, las parejas (línea, en, tr) y las líneas que no son de ninguna clase."""
    name, entries, odd, pending = "", [], [], None
    for number, line in enumerate(text.lstrip("\ufeff").split("\n"), 1):
        line = line.rstrip("\r")
        if not line.strip() or line.startswith("#"):
            continue
        if line.startswith("name ="):
            name = line[6:].strip()
        elif line.startswith("en: "):
            pending = line[4:]
        elif line.startswith("tr:") and pending is not None:
            entries.append((number, pending, line[3:].removeprefix(" ")))
            pending = None
        else:
            odd.append(number)
    return name, entries, odd


def holes(text):
    return sorted(set(re.findall(r"\{\w*\}", text.replace("{{", "").replace("}}", ""))))


def check(path, raw, template, before):
    """Errores, avisos, cambios sobre traducciones que ya había y cuánto está traducido."""
    errors, notes, changes = [], [], []
    code = FILE.fullmatch(path)[1]
    if code.lower() in ("es", "en"):
        return [f"`{path}`: Spanish and English live in the code · El español y el inglés van en el código."], [], [], 0
    if len(raw) > 300_000:
        return [f"`{path}`: too big · demasiado grande."], [], [], 0
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        return [f"`{path}`: not UTF-8 · no está en UTF-8."], [], [], 0
    name, entries, odd = parse(text)
    if not name:
        errors.append(f"`{path}`: `name =` is missing · falta `name =`.")
    elif len(name) > 40 or LINK.search(name):
        errors.append(f"`{path}`: `name =` must be just the language's name · tiene que ser solo el nombre del idioma.")
    if odd:
        errors.append(f"`{path}`: unreadable lines · líneas que no se entienden: {', '.join(map(str, odd[:15]))}.")
    old = {en: tr for _, en, tr in parse(before)[1]}
    seen, unknown, done = set(), [], set()
    for number, en, tr in entries:
        where = f"`{path}` line · línea {number}"
        if en in seen:
            errors.append(f"{where}: repeated text · texto repetido.")
        seen.add(en)
        if en not in template:
            unknown.append(number)
        if not tr:
            continue
        done.add(en)
        if holes(en) != holes(tr):
            errors.append(f"{where}: keep the same {{braces}} · deja las mismas {{llaves}}: {' '.join(holes(en)) or '—'}")
        if en in FILTERS and len(tr.split()) != 1:
            errors.append(f"{where}: filter words are one word · los filtros son una sola palabra.")
        if set(LINK.findall(tr)) - set(LINK.findall(en)):
            errors.append(f"{where}: links are not allowed · no se admiten enlaces.")
        # Cc son los de control y Cf los invisibles, como los que dan la vuelta al texto.
        if any(unicodedata.category(c) in ("Cc", "Cf") and c not in "\u200c\u200d" for c in tr):
            errors.append(f"{where}: invisible characters · caracteres invisibles.")
        if old.get(en) and old[en] != tr:
            changes.append((en, old[en], tr))
    if unknown:
        notes.append(f"`{path}`: {len(unknown)} texts aren't in the program, so they'll be ignored (first at line {unknown[0]}) · "
                     f"{len(unknown)} textos no están en el programa y no se usarán (el primero, en la línea {unknown[0]}).")
    dropped = [en for en, tr in old.items() if tr and en not in done and en in template]
    if dropped:
        notes.append(f"`{path}`: removes {len(dropped)} existing translations · quita {len(dropped)} traducciones que había.")
    percent = round(100 * len(done & template) / max(len(template), 1))
    return errors, notes, changes, percent


def review(files, read):
    """`files`: (ruta, estado) del pull request. `read(ruta)`: sus bytes. Devuelve la etiqueta y el comentario."""
    template = {en for _, en, _ in parse((ROOT / "lang/plantilla.txt").read_text(encoding="utf-8"))[1]}
    errors, notes, changes, progress, outside = [], [], [], [], []
    for path, status in files:
        if not FILE.fullmatch(path) or status not in ("added", "modified"):
            outside.append(path)
            continue
        local = ROOT / path
        before = local.read_text(encoding="utf-8") if local.exists() else ""
        e, n, c, percent = check(path, read(path), template, before)
        errors += e
        notes += n
        changes += c
        progress.append(f"`{path}`: {percent} % translated · traducido")

    label = BROKEN if errors else BY_HAND if outside else VALID
    title = {
        BROKEN: "❌ Needs fixing · Hay que corregirlo",
        BY_HAND: "👀 A person has to review this · Tiene que revisarlo una persona",
        VALID: "✅ Valid. Waiting for the maintainer to merge · Válido. Falta que se acepte a mano",
    }[label]
    lines = [MARK, f"### {title}", ""] + [f"- {p}" for p in progress]
    if errors:
        lines += ["", "**Errors · Errores**"] + [f"- {e}" for e in errors[:20]]
        if len(errors) > 20:
            lines.append(f"- … +{len(errors) - 20}")
    if outside:
        # Los nombres los pone quien propone: en bloque de código, para que no formateen ni avisen a nadie.
        lines += ["", "**Not reviewed by the bot · El bot no revisa:**", ""]
        lines += ["    " + " ".join(p.split()) for p in outside[:20]]
    if notes:
        lines += ["", "**Notes · Avisos**"] + [f"- {n}" for n in notes]
    if changes:
        lines += ["", f"**Changes to existing translations · Cambios en lo que ya estaba traducido ({len(changes)})**", ""]
        for en, old, new in changes[:30]:
            lines += [f"    en:    {en}", f"    antes: {old}", f"    ahora: {new}", ""]
    lines += ["", "_The bot checks the format, not whether the translation is right. · El bot mira el formato, no si la traducción es buena._"]
    return label, "\n".join(lines)


def gh(*args):
    return subprocess.run(["gh", *args], check=True, capture_output=True).stdout


def main():
    repo, number, head = os.environ["GITHUB_REPOSITORY"], os.environ["PR"], os.environ["HEAD_SHA"]
    listed = gh("api", "--paginate", f"repos/{repo}/pulls/{number}/files", "--jq", ".[] | [.filename, .status] | @json")
    files = [tuple(json.loads(line)) for line in listed.decode("utf-8").splitlines()]
    if not any(path.startswith("lang/") for path, _ in files):
        return 0
    label, comment = review(files, lambda path: gh("api", "-H", "Accept: application/vnd.github.raw", f"repos/{repo}/contents/{path}?ref={head}"))

    for name, color in (VALID, BROKEN, BY_HAND):
        gh("label", "create", name, "--color", color, "--force", "-R", repo)
    current = gh("api", f"repos/{repo}/issues/{number}/labels", "--jq", ".[].name").decode("utf-8").splitlines()
    edit = ["pr", "edit", number, "-R", repo, "--add-label", label[0]]
    for name, _ in (VALID, BROKEN, BY_HAND):
        if name != label[0] and name in current:
            edit += ["--remove-label", name]
    gh(*edit)

    mine = f'.[] | select(.user.login == "github-actions[bot]" and (.body | startswith("{MARK}"))) | .id'
    found = gh("api", "--paginate", f"repos/{repo}/issues/{number}/comments", "--jq", mine).split()
    with tempfile.NamedTemporaryFile("w", encoding="utf-8", suffix=".md", delete=False) as body:
        body.write(comment)
    target = (["-X", "PATCH", f"repos/{repo}/issues/comments/{found[0].decode()}"] if found else [f"repos/{repo}/issues/{number}/comments"])
    gh("api", *target, "-F", f"body=@{body.name}")
    print(comment)
    return 1 if label == BROKEN else 0


if __name__ == "__main__":
    sys.exit(main())
