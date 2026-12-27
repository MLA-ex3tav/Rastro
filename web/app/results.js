import { readFileSync } from "node:fs";

// The Windows measurement scripts write JS assignments. Only read the JSON.
function data(file) {
  const source = readFileSync(file, "utf8");
  return JSON.parse(
    source.slice(source.indexOf("{"), source.lastIndexOf("}") + 1),
  );
}
const median = (values) =>
  [...values].sort((a, b) => a - b)[Math.floor(values.length / 2)];
const mean = (values) =>
  Math.round(values.reduce((a, b) => a + b, 0) / values.length);

export function results() {
  const { runs, version, previous } = data("benchmark.js");
  const measured = data("tasks.js");
  return [
    {
      title: "Abrir una ventana",
      version,
      previous: previous.version,
      times: [
        mean(runs.map(([, w]) => median(w))),
        mean(runs.map(([path]) => previous.times[path])),
        mean(runs.map(([, , r]) => median(r))),
      ],
      // La copia instalada deja una ventana preparada: se mide aparte, desde la 0.7.4.
      ready: runs.every((run) => run[3]?.length)
        ? mean(runs.map((run) => median(run[3])))
        : null,
    },
    ...measured.tasks.map(([title, ...samples]) => ({
      title,
      previous: measured.previous,
      version: measured.version,
      times: samples.map(median),
    })),
  ];
}
