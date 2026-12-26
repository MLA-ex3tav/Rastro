import { writeFileSync } from "node:fs";

// A fixed seed keeps the ridges and the forest identical across builds.
export function generateLandscape() {
  let seed = 913;
  const random = () => (seed = (seed * 16807) % 2147483647) / 2147483647;
  const round = Math.round;
  let svg =
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1800 820" preserveAspectRatio="none"><defs>';
  for (const [id, top, bottom] of [
    ["snow", "#afdbff", "#eefaff"],
    ["peak", "#78b8f1", "#dbf3ff"],
    ["hill", "#4894de", "#a4d5ff"],
    ["forest", "#286cb8", "#5798d7"],
    ["pine", "#124e95", "#173f79"],
    ["near", "#0d305b", "#081e3e"],
  ])
    svg += `<linearGradient id="${id}" x2="0" y2="1"><stop stop-color="${top}"/><stop offset="1" stop-color="${bottom}"/></linearGradient>`;
  svg += "</defs>";
  const layers = [];
  function ridge(points, rough, color, trees = 0) {
    const line = [];
    function edge(x, y, X, Y, amp) {
      if (X - x < 5) {
        line.push([x, round(y)]);
        return;
      }
      const mid = round((X + x) / 2),
        h = (y + Y) / 2 + (random() - 0.5) * amp;
      edge(x, y, mid, h, amp * 0.59);
      edge(mid, h, X, Y, amp * 0.59);
    }
    for (let i = 1; i < points.length; i++)
      edge(...points[i - 1], ...points[i], rough);
    line.push(points.at(-1));
    let path = "M" + line.join(" ") + "V820H0Z";
    if (trees)
      for (const [x, y] of line) {
        if ((x > 440 && x < 1360) || random() < (trees > 100 ? 0.66 : 0.25))
          continue;
        const h = round(trees * (0.2 + random() ** 2)),
          w = round(h * 0.19);
        path += `M${x} ${y - h}`;
        for (const side of [1, -1]) {
          for (let j = 1; j <= 6; j++) {
            const v = side === 1 ? j : 7 - j;
            const a = [
              x + side * round((w * v) / 6),
              round(y - h + (h * v) / 6),
            ];
            const b = [
              x + side * round((w * v) / 10),
              round(y - h + (h * (v - 0.45)) / 6),
            ];
            path += "L" + (side === 1 ? [a, b] : [b, a]).join(" ");
          }
          if (side === 1) path += "L" + x + " " + (y + 9);
        }
        path += "Z";
      }
    layers.push(`<path fill="url(#${color})" d="${path}"/>`);
  }
  ridge(
    [
      [0, 174],
      [96, 214],
      [218, 118],
      [312, 215],
      [393, 184],
      [610, 316],
      [930, 368],
      [1340, 217],
      [1400, 236],
      [1555, 135],
      [1618, 183],
      [1710, 100],
      [1800, 168],
    ],
    38,
    "snow",
  );
  ridge(
    [
      [0, 130],
      [71, 188],
      [108, 178],
      [260, 286],
      [344, 248],
      [520, 330],
      [950, 451],
      [1230, 342],
      [1460, 265],
      [1576, 210],
      [1623, 238],
      [1800, 146],
    ],
    32,
    "peak",
  );
  ridge(
    [
      [0, 238],
      [93, 282],
      [142, 269],
      [380, 393],
      [704, 515],
      [1220, 475],
      [1532, 334],
      [1660, 305],
      [1800, 216],
    ],
    26,
    "hill",
  );
  ridge(
    [
      [0, 337],
      [182, 394],
      [356, 464],
      [987, 633],
      [1475, 489],
      [1690, 379],
      [1800, 354],
    ],
    12,
    "forest",
    24,
  );
  ridge(
    [
      [0, 441],
      [182, 546],
      [444, 594],
      [951, 740],
      [1575, 582],
      [1800, 462],
    ],
    20,
    "pine",
    72,
  );
  ridge(
    [
      [0, 600],
      [125, 666],
      [567, 778],
      [1120, 765],
      [1650, 682],
      [1800, 595],
    ],
    18,
    "near",
    157,
  );
  function save(name, paths) {
    writeFileSync("public/" + name + ".svg", svg + paths.join("") + "</svg>");
  }
  save("valle", layers);
  save("cumbres", layers.slice(0, 2));
  save("laderas", layers.slice(2, 4));
  save("pinos", layers.slice(4));
}
