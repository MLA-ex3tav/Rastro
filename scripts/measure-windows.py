"""Compare visible folder opening times on an interactive Windows desktop.

    python scripts/measure-windows.py rastro.exe [rastro-anterior.exe]   escribe web/benchmark.js
    python scripts/measure-windows.py --grande rastro.exe                carpetas de hasta 100.000 archivos, solo lo enseña
"""
import ctypes as c
from ctypes import wintypes as w
from datetime import date
import hashlib
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import sys
from time import perf_counter, sleep

root = Path(__file__).resolve().parents[1]
web = root / "web/benchmark.js"
# rastro-bench keeps the results of a PC apart from those on the website.
output = Path(os.environ["RASTRO_BENCH_OUT"]) / "benchmark.js" if "RASTRO_BENCH_OUT" in os.environ else web
prefix = "const benchmark = "
ROUNDS = 5
paths = [r"C:\Users", r"C:\Windows\System32", r"C:\Windows\WinSxS"]
u, g = c.windll.user32, c.windll.gdi32
u.SetProcessDpiAwarenessContext(c.c_void_p(-4))


def bind(func, result, *args):
    func.restype, func.argtypes = result, args
    return func


H, I, P = w.HANDLE, c.c_int, c.c_void_p
find = bind(u.FindWindowExW, H, H, H, w.LPCWSTR, w.LPCWSTR)
visible = bind(u.IsWindowVisible, I, H)
get_title = bind(u.GetWindowTextW, I, H, w.LPWSTR, I)
owner = bind(u.GetWindowThreadProcessId, w.DWORD, H, P)
close = bind(u.PostMessageW, I, H, w.UINT, w.WPARAM, w.LPARAM)
rect = bind(u.GetWindowRect, I, H, P)
screen = bind(u.GetDC, H, H)
release = bind(u.ReleaseDC, I, H, H)
make_dc = bind(g.CreateCompatibleDC, H, H)
make_bitmap = bind(g.CreateCompatibleBitmap, H, H, I, I)
select = bind(g.SelectObject, H, H, H)
under, top = bind(u.WindowFromPoint, H, w.POINT), bind(u.GetAncestor, H, H, w.UINT)
cloak = bind(c.windll.dwmapi.DwmGetWindowAttribute, c.c_long, H, w.DWORD, P, w.DWORD)
blt = bind(g.BitBlt, I, H, I, I, I, I, H, I, I, w.DWORD)
pixels = bind(g.GetDIBits, I, H, H, I, I, P, P, I)
delete = bind(g.DeleteObject, I, H)
delete_dc = bind(g.DeleteDC, I, H)


def windows(cls):
    h = None
    while (h := find(None, h, cls, None)):
        yield h


def cloaked(h):
    """Ya mostrada para Windows, pero sin salir en la pantalla."""
    value = w.DWORD()
    cloak(h, 14, c.byref(value), 4)
    return value.value


def frame(h):
    # What the screen shows, so opening animations count and the program is not disturbed.
    # Hash only the central list area. No screenshots are saved.
    r = w.RECT()
    if not rect(h, c.byref(r)):
        raise RuntimeError("Window closed")
    width, height = r.right-r.left, r.bottom-r.top
    if width < 200 or height < 160:
        raise RuntimeError("Invalid window size")
    x, y = r.left+int(width*.3), r.top+int(height*.3)
    width, height = int(width*.45), int(height*.5)
    src = screen(None)
    dc = make_dc(src)
    bmp = make_bitmap(src, width, height)
    old = select(dc, bmp)
    try:
        if not blt(dc, 0, 0, width, height, src, x, y, 0xCC0020):
            raise RuntimeError("BitBlt failed")
        select(dc, old)
        header = (I*10)(40, width, -height, 0x200001)
        buf = c.create_string_buffer(width*height*4)
        if pixels(dc, bmp, 0, height, buf, header, 0) != height:
            raise RuntimeError("Incomplete frame")
        return hashlib.sha256(buf).digest()
    finally:
        select(dc, old)
        delete(bmp)
        delete_dc(dc)
        release(None, src)


def on_top(h):
    r = w.RECT()
    rect(h, c.byref(r))
    return over(r) == h


def over(r):
    return top(under(w.POINT((r.left+r.right)//2, (r.top+r.bottom)//2)), 2)


def culprit(h):
    r, name, title = w.RECT(), c.create_unicode_buffer(100), c.create_unicode_buffer(200)
    rect(h, c.byref(r))
    other = over(r)
    u.GetClassNameW(H(other), name, 100)
    get_title(other, title, 200)
    return f"{name.value} «{title.value}»"


class Startup(c.Structure):
    _fields_ = [("cb", w.DWORD), ("names", w.LPWSTR*3), ("numbers", w.DWORD*8), ("show", w.WORD), ("size", w.WORD), ("more", P), ("std", H*3)]


class Started(c.Structure):
    _fields_ = [("process", H), ("thread", H), ("pid", w.DWORD), ("tid", w.DWORD)]


class Label(c.Structure):
    _fields_ = [("sid", P), ("attributes", w.DWORD)]


def plain_token():
    """GitHub runs everything as administrator, where Rastro keeps no window waiting. People do not."""
    if not c.windll.shell32.IsUserAnAdmin():
        return None
    adv = c.WinDLL("advapi32", use_last_error=True)
    kernel = c.WinDLL("kernel32", use_last_error=True)
    bind(kernel.GetCurrentProcess, H)
    bind(adv.OpenProcessToken, I, H, w.DWORD, P)
    bind(adv.CreateRestrictedToken, I, H, w.DWORD, w.DWORD, P, w.DWORD, P, w.DWORD, P, P)
    bind(adv.ConvertStringSidToSidW, I, w.LPCWSTR, P)
    bind(adv.SetTokenInformation, I, H, I, P, w.DWORD)
    mine, token, sid = H(), H(), P()
    # LUA_TOKEN: what Windows itself gives an administrator who has not accepted the prompt. Then medium integrity.
    if not (adv.OpenProcessToken(kernel.GetCurrentProcess(), 0xF01FF, c.byref(mine))
            and adv.CreateRestrictedToken(mine, 4, 0, None, 0, None, 0, None, c.byref(token))
            and adv.ConvertStringSidToSidW("S-1-16-8192", c.byref(sid))
            and adv.SetTokenInformation(token, 25, c.byref(Label(sid, 0x20)), c.sizeof(Label))):
        raise c.WinError(c.get_last_error())
    return token


def launch(exe, argument, cwd=None):
    """Opens it as a normal user and returns its process number."""
    if TOKEN is None:
        return subprocess.Popen([exe, argument], cwd=cwd).pid
    adv = c.WinDLL("advapi32", use_last_error=True)
    bind(adv.CreateProcessAsUserW, I, H, w.LPCWSTR, w.LPWSTR, P, P, I, w.DWORD, P, w.LPCWSTR, P, P)
    startup, started = Startup(cb=c.sizeof(Startup)), Started()
    line = c.create_unicode_buffer(subprocess.list2cmdline([str(exe), argument]))
    if not adv.CreateProcessAsUserW(TOKEN, None, line, None, None, 0, 0, None, str(cwd) if cwd else None, c.byref(startup), c.byref(started)):
        raise c.WinError(c.get_last_error())
    shut = bind(c.windll.kernel32.CloseHandle, I, H)
    shut(started.process)
    shut(started.thread)
    return started.pid


TOKEN = plain_token()


def waiting(exe):
    """Deja una ventana preparada y la devuelve con su proceso."""
    launch(exe, "--standby", Path(exe).parent)
    end = perf_counter() + 10
    while perf_counter() < end:
        if h := find(None, None, "RastroVentana", "Rastro en espera"):
            sleep(1)
            pid = w.DWORD()
            owner(h, c.byref(pid))
            return h, pid.value
        sleep(.05)
    raise RuntimeError("No window waiting: this build has no --standby")


def calm(limit=8):
    """Waits until the processor is resting, so one measurement does not pay for the previous one."""
    times = [w.ULARGE_INTEGER() for _ in range(3)]
    before, end, quiet = None, perf_counter() + limit, 0
    while perf_counter() < end and quiet < 2:
        c.windll.kernel32.GetSystemTimes(*map(c.byref, times))
        idle, kernel, user = (t.value for t in times)
        if before:
            total = kernel + user - before[1]
            quiet = quiet + 1 if total and 1 - (idle - before[0]) / total < .06 else 0
        before = idle, kernel + user
        sleep(.15)


def measure(path, exe, ready=False):
    cls = "RastroVentana" if exe else "CabinetWClass"
    held, holder = waiting(exe) if ready else (None, 0)
    existing = set(windows(cls)) - {held}
    calm()
    names = [Path(path).name.lower()]
    if path == paths[0]:
        names.append("usuarios")
    start = perf_counter()
    opened = launch(exe, path) if exe else subprocess.Popen(["explorer.exe", path]).pid
    title, pid = c.create_unicode_buffer(512), w.DWORD()
    while perf_counter()-start < 15:
        for h in set(windows(cls))-existing:
            owner(h, c.byref(pid))
            if not visible(h) or cloaked(h) or (exe and pid.value != (holder if ready else opened)):
                continue
            get_title(h, title, len(title))
            if not any(name in title.value.lower() for name in names):
                continue
            previous = None
            try:
                while perf_counter()-start < 20:
                    current = frame(h)
                    now = perf_counter()
                    if current != previous:
                        last, previous = now, current
                    elif now-last >= 1.2:
                        if cloaked(h) or not on_top(h):
                            raise RuntimeError("Something covers the window: " + culprit(h))
                        return round((last-start)*1000)
                    sleep(.004)
            finally:
                close(h, 0x10, 0, 0)
                sleep(.5)
            raise RuntimeError("List did not stabilize")
        sleep(.002)
    raise RuntimeError("No new window for " + path)


def summary(times):
    """The median, and how far a typical run is from it."""
    middle = median(times)
    return f"{middle:.0f}|{median(abs(t - middle) for t in times) / middle * 100:.0f}"


def steady(path, exe, ready=False):
    """Something passing in front of the window spoils a measurement: it is repeated."""
    for left in (2, 1, 0):
        try:
            return measure(path, exe, ready)
        except RuntimeError as problem:
            if not left:
                raise
            print("Se repite:", problem, flush=True)
            sleep(2)


def check(name):
    exe = Path(name).resolve(strict=True)
    if exe.name.lower() != 'rastro.exe':
        raise ValueError("Use rastro.exe, not an installer")
    version = subprocess.check_output(
        ['powershell.exe', '-NoProfile', '-Command',
         '(Get-Item -LiteralPath $env:BENCH_EXE).VersionInfo.ProductVersion'],
        env={**os.environ, 'BENCH_EXE': str(exe)}, text=True).strip()
    if not version or not all(n.isdigit() for n in version.split('.')):
        raise ValueError('Invalid executable version')
    return exe, version, hashlib.sha256(exe.read_bytes()).hexdigest()


def big(name):
    """Las carpetas que publican otros exploradores. No toca la web."""
    exe = check(name)[0]
    base = Path(os.environ["LOCALAPPDATA"]) / "RastroPruebas" / "aperturas"
    folders = {}
    for count in (0, 1_000, 10_000, 100_000):
        folder = folders[count] = base / f"carpeta-{count}"
        folder.mkdir(parents=True, exist_ok=True)
        for i in range(len(os.listdir(folder)), count):
            (folder / f"archivo_{i:06}.txt").touch()
    sleep(5)
    apps = {"Explorador": (None, False), "Rastro desde cero": (exe, False), "Rastro preparado": (exe, True)}
    for count, folder in folders.items():
        times = {label: [] for label in apps}
        for attempt in range(4):
            for label, (app, ready) in apps.items():
                took = measure(str(folder), app, ready)
                # La primera no cuenta: es la que carga la caché del disco.
                if attempt:
                    times[label].append(took)
        print(f"{count:>7} archivos | " + " | ".join(f"{k}: {median(v)} ms {v}" for k, v in times.items()), flush=True)


def main():
    if sys.argv[1] == "--grande":
        return big(sys.argv[2])
    # Optional second executable: the previous version, measured in the same run.
    apps = [check(name) for name in sys.argv[1:3]]
    exe, version, _ = apps[0]
    old = json.loads(web.read_text(encoding='utf8').removeprefix(prefix).strip().rstrip(';'))
    # Each column: Explorer, Rastro, Rastro with a window waiting (as when installed) and the previous version.
    runs = [[path, [], [], [], []] for path in paths]
    slots = [(None, False), (exe, False), (exe, True), *((app[0], False) for app in apps[1:])]
    order = list(range(1, len(slots)+1))
    # Unrecorded warm-up, so the first program does not pay for the cold disk cache.
    names = ["Explorador de Windows", "Rastro " + version, f"Rastro {version}, ventana preparada", *("Rastro " + app[1] for app in apps[1:])]
    done, total = 0, len(paths) * len(slots) * (ROUNDS + 1)

    def advance(path, slot, turn):
        # For rastro-bench: the share already done and what comes next.
        print(f"% {done / total:.4f}\n@ Abrir {path}   ·   {names[slot - 1]}   ·   {turn}", flush=True)

    for path in paths:
        for slot in order:
            advance(path, slot, "calentando")
            steady(path, *slots[slot-1])
            done += 1
    for attempt in range(ROUNDS):
        for row in runs:
            for slot in (order if attempt % 2 == 0 else order[::-1]):
                advance(row[0], slot, f"vuelta {attempt + 1} de {ROUNDS}")
                row[slot].append(steady(row[0], *slots[slot-1]))
                done += 1
                print(row[0], slot, row[slot], flush=True)
    if any(binary != hashlib.sha256(app.read_bytes()).hexdigest() for app, _, binary in apps):
        raise RuntimeError('Executable changed during measurement')
    today = date.today().isoformat()
    if len(apps) == 2:
        previous = dict(version=apps[1][1], date=today, times={row[0]: median(row[4]) for row in runs})
    else:
        previous = dict(version=old['version'], date=old['date'], times={row[0]: median(row[2]) for row in old['runs']})
    data = dict(version=version, date=today, runs=[row[:4] for row in runs], previous=previous)
    temp = output.with_suffix('.tmp')
    temp.write_text(prefix + json.dumps(data, indent=2) + ';\n', encoding='utf8')
    temp.replace(output)
    for row in runs:
        for slot, name in enumerate(names, 1):
            print(f"= Abrir {row[0]}|{name}|{summary(row[slot])}")


if __name__ == '__main__':
    main()
