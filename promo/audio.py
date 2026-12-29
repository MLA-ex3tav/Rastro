"""Música y efectos del video, sintetizados desde cero (sin muestras de terceros).
Uso: python promo/audio.py salida.wav"""
import sys, wave
import numpy as np

SR, DUR = 48000, 35
N = SR * DUR
rng = np.random.default_rng(7)
music = np.zeros((N, 2)); fx = np.zeros((N, 2))


def add(bus, t, x, gain=1.0, pan=0.0):
    i = int(t * SR); x = x[: max(0, N - i)]
    bus[i:i + len(x), 0] += x * gain * np.sqrt((1 - pan) / 2) * 1.414
    bus[i:i + len(x), 1] += x * gain * np.sqrt((1 + pan) / 2) * 1.414


def tt(d): return np.arange(int(d * SR)) / SR
def hz(n): return 440 * 2 ** ((n - 69) / 12)


def band(x, lo, hi):
    f = np.fft.rfftfreq(len(x), 1 / SR); s = np.fft.rfft(x)
    return np.fft.irfft(s / (1 + (lo / np.maximum(f, 1)) ** 4) / (1 + (f / hi) ** 4), len(x))


def fade(x, a=.002, r=.01):
    n, m = int(a * SR), int(r * SR); x = x.copy()
    x[:n] *= np.linspace(0, 1, n); x[-m:] *= np.linspace(1, 0, m); return x


def tone(n, d, bright=6, decay=5, detune=.0):
    """Suma de armónicos; los agudos se apagan antes, como en una cuerda."""
    t = tt(d); y = 0
    for k in range(1, 15):
        f = hz(n) * k
        if f > 15000: break
        y = y + np.sin(2 * np.pi * f * (1 + detune) * t + k) / k * np.exp(-t * (decay + k * k / bright))
    return fade(y)


def kick():
    t = tt(.32); return fade(np.sin(2 * np.pi * (46 * t + 9 * (1 - np.exp(-t * 28)) / 2.2)) * np.exp(-t * 11) + band(rng.normal(size=len(t)), 1500, 7000) * np.exp(-t * 300) * .25, .0005)
def clap():
    t = tt(.22); return fade(band(rng.normal(size=len(t)), 900, 6500) * (np.exp(-t * 26) + .7 * np.exp(-((t - .012) / .004) ** 2)))
def hat(d=.05):
    t = tt(d + .03); return fade(band(rng.normal(size=len(t)), 7500, 15000) * np.exp(-t / d * 4))
def whoosh(d=.45):
    t = tt(d); n = rng.normal(size=len(t)); p = t / d
    return fade((band(n, 200, 900) * (1 - p) + band(n, 900, 5000) * p) * np.sin(np.pi * p ** 1.6) ** 2, .01, .03)
def boom():
    t = tt(1.4); return fade(np.sin(2 * np.pi * (40 * t + 5 * (1 - np.exp(-t * 14)))) * np.exp(-t * 3.2) + band(rng.normal(size=len(t)), 100, 1800) * np.exp(-t * 9) * .3)
def click(f=2600):
    t = tt(.05); return fade(np.sin(2 * np.pi * f * t) * np.exp(-t * 170) * .5 + band(rng.normal(size=len(t)), 1500, 8000) * np.exp(-t * 230) * .8, .0003)


K, C, H, HO, W, B = kick(), clap(), hat(), hat(.16), whoosh(), boom()
CH = [(41, [65, 69, 72, 76]), (43, [67, 71, 74, 79]), (45, [64, 69, 72, 76]), (48, [64, 67, 72, 79])]  # Fa Sol La- Do
kicks = []


def groove(a, b, drums=True, arp=True, chords=True, bass=True):
    for s in range(round(a * 8), round(b * 8)):
        t = s / 8; root, notes = CH[int(t // 2) % 4]
        if drums:
            if s % 4 == 0: add(music, t, K, .62); kicks.append(t)
            if s % 8 == 4: add(music, t, C, .30)
            add(music, t, HO if s % 4 == 2 else H, .13 if s % 4 == 2 else .06, .25 if s % 2 else -.2)
        if arp:
            n = notes[[0, 2, 1, 3, 2, 0, 3, 1][s % 8]] + (12 if s % 16 > 11 else 0)
            for dl, g in ((0, 1), (.1875, .32), (.375, .13)):
                add(music, t + dl, tone(n, .45, 9, 6), .095 * g, .45 if (s + (dl > 0)) % 2 else -.45)
        if bass and s % 4 != 0:
            add(music, t, tone(root - 0, .14, 14, 5), .27)
        if chords and s % 16 in (0, 6, 12):
            for j, n in enumerate(notes):
                add(music, t, tone(n, .8, 16, 4, .0015 * (-1) ** j), .055, (-.6, .6, -.25, .25)[j])


# 0-2: casi nada, y el parpadeo
for t in (0, .5, 1, 1.5): add(fx, t, click(1700), .5)
add(music, 0, fade(tone(41, 1.8, 5, .6), .3, .3), .22)
groove(2, 4.5); groove(5, 7.5)
# carreras: el ritmo calla para que se oiga el tiempo real
groove(11, 12.5, chords=True); groove(14.75, 16); groove(16, 27)
groove(27, 30.5, arp=True, bass=True)
# acorde final
for t, r, ns in ((31, 41, [65, 69, 72, 76, 81]), (32, 48, [64, 67, 72, 76, 84])):
    add(music, t, tone(r - 12 if r > 45 else r, 3 if r > 45 else 1.1, 8, 1), .36)
    for j, n in enumerate(ns): add(music, t + j * .035, tone(n, 2.9 if r > 45 else 1.2, 18, 1.3), .1, (-.6, .6, -.3, .3, 0)[j])
for j, n in enumerate((72, 76, 79, 84, 88)): add(music, 31.5 + j * .125, tone(n, .8, 9, 4), .08, (j % 2 - .5))

# la música cede ante cada bombo
duck = np.ones(N); d = tt(.24); shape = 1 - .45 * np.exp(-d * 14)
dry = music.copy()
for t in kicks:
    i = int(t * SR); duck[i:i + len(d)] = np.minimum(duck[i:i + len(d)], shape[: N - i])
kb = np.zeros((N, 2))
for t in kicks: add(kb, t, K, .62)
music = (dry - kb) * duck[:, None] + kb

# efectos
for t in (2, 31): add(fx, t - .22, W[::-1], .35); add(fx, t, B, .62)
add(fx, 2.5, click(3200), .5)
for t in (5, 7.5, 12.5, 16, 20, 24, 27): add(fx, t - .3, W, .42)
for t in (11, 14.75): add(fx, t - .3, W, .5); add(fx, t, B, .55)
for t in (5.43, 31.03): add(fx, t, C, .35); add(fx, t, tone(84, .9, 20, 5), .16); add(fx, t, tone(91, .9, 20, 5), .1)
# carreras: un chasquido por cada tramo copiado, en su tiempo medido
for go, r, w in ((9, .3048, 1.5654), (13.5, .1853, .9577)):
    for t in np.arange(go - 1, go - .01, .5): add(fx, t, click(1500), .45)
    add(fx, go, K, .5)
    for u in np.linspace(0, r, 14): add(fx, go + u, click(3000 + 5000 * u), .2, -.6)
    for u in np.linspace(0, w, 22): add(fx, go + u, click(900), .16, .6)
    for j, n in enumerate((84, 88, 91)): add(fx, go + r + j * .03, tone(n, .9, 20, 4), .17, -.4)
    add(fx, go + w, tone(48, .5, 4, 7), .4, .5)
for t in (16.5, 16.75, 17, 17.25, 17.5): add(fx, t, click(2100 + rng.integers(-250, 250)), .75)
for t in (21, 21.75, 22.5): add(fx, t, click(2400), .7)
add(fx, 24.5, click(2400), .7); add(fx, 25.1, click(1500), .6); add(fx, 25.35, W, .2); add(fx, 25.95, click(1100), .9)
for j, t in enumerate((27, 28, 29, 29.5, 30)): add(fx, t, B[: SR // 2] * np.linspace(1, 0, SR // 2), .4)

x = music * .9 + fx * .8
x = np.tanh(x / np.abs(x).max() * 1.7); x *= .89 / np.abs(x).max()
x[-int(.5 * SR):] *= np.linspace(1, 0, int(.5 * SR))[:, None]
with wave.open(sys.argv[1], "wb") as f:
    f.setnchannels(2); f.setsampwidth(2); f.setframerate(SR)
    f.writeframes((x * 32767).astype("<i2").tobytes())
