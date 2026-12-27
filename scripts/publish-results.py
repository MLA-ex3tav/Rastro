"""Put on the website what rastro-bench measured on this PC. The branch and the files being edited are not touched.

    python scripts/publish-results.py RESULTS_FOLDER [benchmark.js] [tasks.js] [--probar]   con --probar hace el commit, pero no lo sube
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

root = Path(__file__).resolve().parents[1]
FILES = ("benchmark.js", "tasks.js")
HIDDEN = {"creationflags": subprocess.CREATE_NO_WINDOW}


def run(*command, **more):
    env = {**os.environ, "GIT_TERMINAL_PROMPT": "0", **more}
    done = subprocess.run(command, cwd=root, env=env, capture_output=True, text=True, encoding="utf8", **HIDDEN)
    if done.returncode:
        said = done.stderr.strip().splitlines() or ["sin explicación"]
        raise RuntimeError(f"{command[0]} {command[1]}: {said[-1]}")
    return done.stdout.strip()


def read(file):
    text = file.read_text(encoding="utf8")
    return json.loads(text[text.index("{"):text.rindex("}") + 1])


def commit(files, version):
    """The commit on top of what is published now, or None if the website already says the same."""
    run("git", "fetch", "--quiet", "origin", "main")
    base = run("git", "rev-parse", "FETCH_HEAD")
    with tempfile.TemporaryDirectory(prefix="rastro-web-") as folder:
        # An index of its own: whatever is half done here stays as it is.
        index = {"GIT_INDEX_FILE": str(Path(folder) / "index")}
        run("git", "read-tree", base, **index)
        for file in files:
            blob = run("git", "hash-object", "-w", "--no-filters", str(file))
            run("git", "update-index", "--cacheinfo", f"100644,{blob},web/{file.name}", **index)
        tree = run("git", "write-tree", **index)
    if tree == run("git", "rev-parse", base + "^{tree}"):
        return None
    return run("git", "commit-tree", tree, "-p", base, "-m", f"Actualizar mediciones de la web\n\nRastro {version}, medido en un PC con rastro-bench.")


def main():
    folder = Path(sys.argv[1])
    print("@ Comprobando las medidas", flush=True)
    version = run("gh", "release", "view", "--json", "tagName", "--jq", ".tagName").removeprefix("v")
    # Measurements of another version stay out: the website compares the latest one.
    wanted = [name for name in FILES if name in sys.argv[2:]] or FILES
    files = [folder / name for name in wanted if (folder / name).exists() and read(folder / name)["version"] == version]
    if not files:
        raise RuntimeError(f"No hay medidas de la {version}, la última publicada")
    print("@ Subiendo los tiempos", flush=True)
    for left in (2, 1, 0):
        new = commit(files, version)
        if new is None:
            return print("La web ya tenía estos tiempos")
        if "--probar" in sys.argv:
            return print(run("git", "show", "--stat", "--format=%H%n%B", new))
        try:
            run("git", "push", "--quiet", "origin", f"{new}:refs/heads/main")
            break
        except RuntimeError:
            # Someone pushed in between: once more, on top of that.
            if not left:
                raise
    print(f"Subido: la web enseñará los tiempos de la {version} en un par de minutos")


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, ValueError, KeyError) as problem:
        print(problem)
        sys.exit(1)
