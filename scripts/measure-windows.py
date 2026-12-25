"""Compare visible folder opening times on an interactive Windows desktop."""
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
output = root / "web/benchmark.js"
prefix = "const benchmark = "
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
paint = bind(u.PrintWindow, I, H, H, I)
pixels = bind(g.GetDIBits, I, H, H, I, I, P, P, I)
delete = bind(g.DeleteObject, I, H)
delete_dc = bind(g.DeleteDC, I, H)


def windows(cls):
    h = None
    while (h := find(None, h, cls, None)):
        yield h


def frame(h):
    # Hash only the central list area. No screenshots are saved.
    r = w.RECT()
    if not rect(h, c.byref(r)):
        raise RuntimeError("Window closed")
    width, height = r.right-r.left, r.bottom-r.top
    if width < 200 or height < 160:
        raise RuntimeError("Invalid window size")
    src = screen(None)
    dc = make_dc(src)
    bmp = make_bitmap(src, width, height)
    old = select(dc, bmp)
    try:
        if not paint(h, dc, 2):
            raise RuntimeError("PrintWindow failed")
        select(dc, old)
        header = (I*10)(40, width, -height, 0x200001)
        buf = c.create_string_buffer(width*height*4)
        if pixels(dc, bmp, 0, height, buf, header, 0) != height:
            raise RuntimeError("Incomplete frame")
        digest = hashlib.sha256()
        data = memoryview(buf).cast('B')
        for y in range(int(height*.3), int(height*.9)):
            start = y*width*4
            digest.update(data[start+int(width*.3)*4:start+int(width*.75)*4])
        return digest.digest()
    finally:
        select(dc, old)
        delete(bmp)
        delete_dc(dc)
        release(None, src)


def measure(path, exe):
    cls = "RastroVentana" if exe else "CabinetWClass"
    existing = set(windows(cls))
    names = [Path(path).name.lower()]
    if path == paths[0]:
        names.append("usuarios")
    start = perf_counter()
    proc = subprocess.Popen([exe or "explorer.exe", path])
    title, pid = c.create_unicode_buffer(512), w.DWORD()
    while perf_counter()-start < 15:
        for h in set(windows(cls))-existing:
            owner(h, c.byref(pid))
            if not visible(h) or (exe and pid.value != proc.pid):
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
                        return round((last-start)*1000)
                    sleep(.004)
            finally:
                close(h, 0x10, 0, 0)
                sleep(.5)
            raise RuntimeError("List did not stabilize")
        sleep(.002)
    raise RuntimeError("No new window for " + path)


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


def main():
    # Optional second executable: the previous version, measured in the same run.
    apps = [check(name) for name in sys.argv[1:3]]
    exe, version, _ = apps[0]
    old = json.loads(output.read_text(encoding='utf8').removeprefix(prefix).strip().rstrip(';'))
    runs = [[path, [], [], []] for path in paths]
    slots = [None, *(app[0] for app in apps)]
    order = list(range(1, len(slots)+1))
    # Unrecorded warm-up, so the first program does not pay for the cold disk cache.
    for path in paths:
        for slot in slots:
            measure(path, slot)
    for attempt in range(5):
        for row in runs:
            for slot in (order if attempt % 2 == 0 else order[::-1]):
                row[slot].append(measure(row[0], slots[slot-1]))
                print(row[0], slot, row[slot], flush=True)
    if any(binary != hashlib.sha256(app.read_bytes()).hexdigest() for app, _, binary in apps):
        raise RuntimeError('Executable changed during measurement')
    today = date.today().isoformat()
    if len(apps) == 2:
        previous = dict(version=apps[1][1], date=today, times={row[0]: median(row[3]) for row in runs})
    else:
        previous = dict(version=old['version'], date=old['date'], times={p: median(r) for p, _, r in old['runs']})
    data = dict(version=version, date=today, runs=[row[:3] for row in runs], previous=previous)
    temp = output.with_suffix('.tmp')
    temp.write_text(prefix + json.dumps(data, indent=2) + ';\n', encoding='utf8')
    temp.replace(output)


if __name__ == '__main__':
    main()
