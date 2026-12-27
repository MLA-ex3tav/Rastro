"""Compare copying and extracting: Windows, the previous Rastro and the new one. Writes web/tasks.js.

    python scripts/measure-tasks.py v0.4.2 v0.4.3 WORK_FOLDER [--compilar]   con --compilar solo prepara los programas
"""
from datetime import date
import json
import os
from pathlib import Path
import shutil
from statistics import median
import subprocess
import sys
import tempfile
import zipfile

root = Path(__file__).resolve().parents[1]
tasks = {"large": "Copiar un archivo grande", "small": "Copiar 1.000 archivos pequeños", "unpack": "Extraer un ZIP de 500 archivos"}
# Not on the page: too noisy to compare versions, and Windows is still ahead.
HIDDEN = {"large"}
ROUNDS, TIMES = 5, 3


def build(tag, work):
    """The code of a published version, plus the option to measure it."""
    copy, exe = work / tag, work / f"rastro-{tag}.exe"
    # A published version does not change; the measuring code might.
    if exe.exists() and exe.stat().st_mtime > (root / "scripts/versus.rs").stat().st_mtime:
        return exe
    print("@ Compilando", tag, flush=True)
    if not copy.exists():
        copy.mkdir(parents=True)
        tar = subprocess.run(["git", "archive", tag], cwd=root, check=True, capture_output=True).stdout
        subprocess.run(["tar", "-x", "-C", str(copy)], input=tar, check=True)
    shutil.copy(root / "scripts/versus.rs", copy / "src/versus.rs")
    main = copy / "src/main.rs"
    text = main.read_text(encoding="utf8")
    if "versus" not in text:
        start = "let args: Vec<String> = std::env::args().collect();\n"
        assert text.count(start) == 1 and text.count("mod app;\n") == 1
        main.write_text(text.replace("mod app;\n", "mod app;\nmod versus;\n").replace(start, start + """
    if let [_, flag, who, task, base, times] = args.as_slice()
        && flag == "--versus"
    {
        return versus::run(who, task, base, times.parse().unwrap());
    }
"""), encoding="utf8")
    subprocess.run(["cargo", "build", "--release", "--locked", "--target-dir", str(work / "target")], cwd=copy, check=True)
    shutil.copy(work / "target/release/rastro.exe", exe)
    return exe


def prepare(base):
    (base / "grande.bin").write_bytes(bytes((i * 31 ^ i >> 9) & 255 for i in range(1 << 20)) * 256)
    (base / "pequeños").mkdir()
    for i in range(1000):
        (base / "pequeños" / f"f_{i:04}.bin").write_bytes(bytes((i + n * 31) & 255 for n in range(4096)))
    (base / "carpeta").mkdir()
    with zipfile.ZipFile(base / "carpeta.zip", "w", zipfile.ZIP_DEFLATED) as out:
        for i in range(500):
            file = base / "carpeta" / f"doc_{i:04}.txt"
            file.write_text("".join(f"Línea {n * i} de una prueba de Rastro.\n" for n in range(160)), encoding="utf8")
            out.write(file, f"carpeta/{file.name}")


def main():
    old, new, work = sys.argv[1], sys.argv[2], Path(sys.argv[3]).resolve()
    exes = [build(tag, work) for tag in (old, new)]
    if "--compilar" in sys.argv:
        return
    who = [(exes[1], "windows"), (exes[0], "rastro"), (exes[1], "rastro")]
    names, done = ["Explorador de Windows", "Rastro " + old[1:], "Rastro " + new[1:]], 0
    times = {task: [[], [], []] for task in tasks}
    with tempfile.TemporaryDirectory(prefix="rastro-tareas-") as base:
        prepare(Path(base))
        for turn in range(ROUNDS):
            for task in tasks:
                # Each round starts with a different one.
                for slot in [(turn + n) % 3 for n in range(3)]:
                    exe, name = who[slot]
                    print(f"% {done / (ROUNDS * len(tasks) * 3):.4f}\n@ {tasks[task]}   ·   {names[slot]}   ·   vuelta {turn + 1} de {ROUNDS}", flush=True)
                    done += 1
                    run = subprocess.run([exe, "--versus", name, task, base, str(TIMES)], capture_output=True, text=True, timeout=300)
                    if run.returncode:
                        raise RuntimeError(f"{task} {name}: {run.stderr}")
                    times[task][slot] += json.loads(run.stdout)
            print(turn + 1, {t: [round(median(s)) for s in v] for t, v in times.items()}, flush=True)
    data = dict(date=date.today().isoformat(), previous=old[1:], version=new[1:],
                tasks=[[label, *times[task]] for task, label in tasks.items() if task not in HIDDEN])
    folder = Path(os.environ.get("RASTRO_BENCH_OUT", root / "web"))
    (folder / "tasks.js").write_text("const measured = " + json.dumps(data, ensure_ascii=False) + ";\n", encoding="utf8")
    for task, label in tasks.items():
        for name, runs in (list(zip(names, times[task]))[n] for n in (0, 2, 1)):
            middle = median(runs)
            print(f"= {label}|{name}|{middle:.0f}|{median(abs(t - middle) for t in runs) / middle * 100:.0f}")


if __name__ == "__main__":
    main()
