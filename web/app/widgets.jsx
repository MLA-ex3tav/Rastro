"use client";
import { useEffect, useState, useRef } from "react";
import {
  FileText,
  FileImage,
  FileCode2,
  FileSpreadsheet,
  AppWindow,
  Zap,
  Search,
  Columns2,
  FileCode,
  Table2,
  ChevronLeft,
  ChevronRight,
  Copy,
  FolderOpen,
  FileArchive,
  Maximize2,
  X,
} from "lucide-react";

export function Release({ repo }) {
  const [label, setLabel] = useState("Última versión");
  useEffect(() => {
    async function refresh() {
      try {
        const response = await fetch(
          "https://api.github.com/repos/MLA-ex3tav/Rastro/releases/latest",
          { signal: AbortSignal.timeout(6000), credentials: "omit" },
        );
        if (!response.ok) return;
        const release = await response.json();
        const asset = release.assets.find(
          (a) => a.name === "Rastro-Instalador.exe",
        );
        if (
          asset?.size &&
          /^v\d+\.\d+\.\d+$/.test(release.tag_name) &&
          !release.prerelease &&
          !release.draft
        )
          setLabel(
            release.tag_name +
              " · " +
              (asset.size / 1e6).toLocaleString("es-CL", {
                maximumFractionDigits: 1,
              }) +
              " MB",
          );
      } catch {
        /* The release link also works offline after reconnecting. */
      }
    }
    refresh();
    const timer = setInterval(() => {
      if (!document.hidden) refresh();
    }, 1800000);
    return () => clearInterval(timer);
  }, []);
  return (
    <a className="release" href={repo + "/releases/latest"}>
      <i />
      {label} · Gratis y de código abierto <ChevronRight size={15} />
    </a>
  );
}

const shots = [
  [
    "doble",
    "Panel doble",
    Columns2,
    "Dos carpetas del proyecto Atlas abiertas lado a lado",
  ],
  [
    "buscar",
    "Búsqueda",
    Search,
    "Ocho resultados de búsqueda para Atlas en distintas carpetas",
  ],
  [
    "codigo",
    "Código",
    FileCode,
    "Vista previa de Brand colors.css junto a la lista de archivos",
  ],
  [
    "tabla",
    "Tabla CSV",
    Table2,
    "Calendario de entregas abierto en la vista previa de Rastro",
  ],
];
export function Demo() {
  const [index, setIndex] = useState(0);
  const modal = useRef(null);
  const [file, label, , alt] = shots[index];
  function step(n) {
    setIndex((i) => (i + n + shots.length) % shots.length);
  }
  function key(e) {
    if (e.key === "ArrowLeft") step(-1);
    if (e.key === "ArrowRight") step(1);
  }
  const image = (
    <img
      key={file}
      src={"./media/" + file + ".png"}
      alt={alt}
      width="1164"
      height="661"
    />
  );
  return (
    <figure aria-label="Capturas de Rastro en inglés" onKeyDown={key}>
      <button
        className="window"
        onClick={() => modal.current.showModal()}
        aria-label={"Ampliar captura · " + label}
      >
        {image}
        <Maximize2 size={20} />
      </button>
      <figcaption>
        {shots.map(([id, title, Icon], i) => (
          <button
            key={id}
            aria-pressed={i === index}
            onClick={() => setIndex(i)}
          >
            <Icon size={18} />
            {title}
          </button>
        ))}
      </figcaption>
      <dialog
        ref={modal}
        aria-label="Capturas ampliadas"
        onClick={(e) => {
          if (e.target === modal.current) modal.current.close();
        }}
      >
        <a
          href={"./media/" + file + ".png"}
          target="_blank"
          rel="noreferrer"
          aria-label="Abrir imagen a tamaño original"
        >
          {image}
        </a>
        <button
          aria-label="Cerrar captura"
          onClick={() => modal.current.close()}
        >
          <X />
        </button>
        <div className="galleryNav">
          <button onClick={() => step(-1)} aria-label="Anterior">
            <ChevronLeft />
          </button>
          <span aria-live="polite">
            {label} · {index + 1} / {shots.length}
          </span>
          <button onClick={() => step(1)} aria-label="Siguiente">
            <ChevronRight />
          </button>
        </div>
      </dialog>
    </figure>
  );
}
const options = [
  [FolderOpen, "Abrir ventana"],
  [Copy, "Copiar archivos"],
  [FileArchive, "Extraer ZIP"],
];
const format = (value) =>
  value.toLocaleString("es-CL", { maximumFractionDigits: 1 });

const files = [
  [FileText, "#1477f4", -22],
  [FileImage, "#8a55dc", 19],
  [FileSpreadsheet, "#049c85", -4],
  [FileCode2, "#ec812a", -23],
  [FileText, "#2173d9", 21],
  [FileImage, "#7959e9", 1],
];

function FileStream({ index }) {
  const Source = [AppWindow, Copy, FileArchive][index];
  return (
    <div className="transfer">
      <div className="runway" aria-hidden="true">
        <div className="folder">
          <Source />
        </div>
        {files.map(([Icon, color, y], i) => (
          <div
            key={i}
            className="flyingFile"
            style={{ color, "--lane": y + "px", "--phase": i }}
          >
            <Icon />
          </div>
        ))}
        <div className="folder destination">
          <Zap fill="currentColor" />
        </div>
      </div>
    </div>
  );
}
export function Charts({ data }) {
  const [index, setIndex] = useState(1);
  const { title, version, previous, times, ready } = data[index];
  const bars = [
    ready && ["ready", "Rastro " + version + ", ventana preparada", ready],
    ["now", "Rastro " + version, times[2]],
    ["before", "Rastro " + previous, times[1]],
    ["windows", "Explorador de Windows", times[0]],
  ].filter(Boolean);
  const ref = useRef(null);
  useEffect(() => {
    const observer = new IntersectionObserver(([entry]) => {
      entry.target.classList.toggle("inView", entry.isIntersecting);
      if (entry.isIntersecting) {
        entry.target.classList.add("seen");
      }
    });
    observer.observe(ref.current);
    return () => observer.disconnect();
  }, []);
  return (
    <div ref={ref} className="charts">
      <div className="tabs">
        {options.map(([Icon, label], i) => (
          <button
            key={label}
            aria-pressed={index === i}
            onClick={() => setIndex(i)}
          >
            <Icon size={18} />
            {label}
          </button>
        ))}
      </div>
      <div className="panel" key={index} aria-live="polite">
        <div>
          <h3>{title}</h3>
          <strong>{format(times[0] / times[2])}×</strong>
          <p>más rápido que el Explorador de Windows en esta prueba.</p>
          {ready && (
            <p className="aside">
              Al instalarlo, Rastro deja una ventana preparada para la próxima
              vez. Puedes quitarla en Ajustes.
            </p>
          )}
        </div>
        <div className="bars">
          {bars.map(([kind, label, time]) => (
            <div key={kind} className={kind}>
              <div className="row">
                <b>{label}</b>
                <span>{format(time)} ms</span>
              </div>
              <div className="track">
                <div
                  style={{ width: (100 * time) / Math.max(...times) + "%" }}
                />
              </div>
            </div>
          ))}
        </div>
        <FileStream index={index} />
      </div>
    </div>
  );
}
