import { ArrowUpRight, Download, Plus, ChartNoAxesColumn } from "lucide-react";
import { Demo, Charts, Release } from "./widgets";
import { results } from "./results";

const repo = "https://github.com/MLA-ex3tav/Rastro";
const support = repo + "/issues";
const download = repo + "/releases/latest/download/Rastro-Instalador.exe";
function Brand() {
  return (
    <a className="brand" href="#inicio">
      <img src="./logo.png" alt="" width="43" height="43" />
      Rastro
    </a>
  );
}
function Install() {
  return (
    <a className="primary" href={download}>
      <svg
        viewBox="0 0 20 20"
        width="19"
        height="19"
        fill="currentColor"
        aria-hidden="true"
      >
        <path d="M0 0h9v9H0zm11 0h9v9h-9zM0 11h9v9H0zm11 0h9v9h-9z" />
      </svg>
      Descargar para Windows
    </a>
  );
}
const features = [
  [
    "Espacio",
    "Vista rápida",
    "Amplía una foto, lee código o mira dentro de un ZIP. Avanza al siguiente archivo con las flechas.",
  ],
  [
    "Alt P",
    "Vista previa",
    "Consulta imágenes, PDF, documentos de Office y hojas CSV junto a tu lista de archivos.",
  ],
  [
    "Alt S",
    "Panel doble",
    "Abre dos carpetas en la misma ventana. Cambia de lado con F6 o abre otra pestaña con Ctrl + T.",
  ],
];
export default function Page() {
  return (
    <>
      <main id="inicio">
        <section className="sky">
          <div className="clouds" aria-hidden="true" />
          <div className="valley" aria-hidden="true">
            <img src="./cumbres.svg" alt="" />
            <img src="./laderas.svg" alt="" />
            <div className="mist" />
            <img src="./pinos.svg" alt="" />
          </div>
          <div className="flock" aria-hidden="true">
            <i />
            <i />
            <i />
            <i />
            <i />
          </div>
          <header className="wrap">
            <Brand />
            <nav>
              <a href="#funciones">Funciones</a>
              <a href="#pruebas">Rendimiento</a>
              <a href="#preguntas">Preguntas</a>
            </nav>
            <div className="links">
              <a href={repo}>
                GitHub <ArrowUpRight size={16} />
              </a>
              <a className="compact" href={download}>
                <Download size={16} /> Descargar
              </a>
            </div>
          </header>
          <div className="intro">
            <Release repo={repo} />
            <h1>
              Tus archivos, <span>a toda velocidad.</span>
            </h1>
            <p>
              Un explorador de archivos para Windows que te deja buscar, copiar
              y previsualizar sin perder el ritmo.
            </p>
            <div className="actions">
              <Install />
              <a className="secondary" href="#pruebas">
                <ChartNoAxesColumn size={19} />
                Ver rendimiento
              </a>
            </div>
          </div>
          <Demo />
        </section>
        <section id="funciones" className="wrap section">
          <h2>Todo a un atajo de distancia.</h2>
          <div className="features">
            {features.map(([keys, title, desc]) => (
              <article key={title}>
                <div>
                  {keys.split(" ").map((k) => (
                    <kbd key={k}>{k}</kbd>
                  ))}
                </div>
                <h3>{title}</h3>
                <p>{desc}</p>
              </article>
            ))}
          </div>
        </section>
        <section id="pruebas">
          <div className="wrap section">
            <h2>Rastro frente a Windows</h2>
            <Charts data={results()} />
          </div>
        </section>
        <section id="preguntas" className="wrap section faq">
          <h2>Antes de instalar</h2>
          <div>
            <details>
              <summary>
                ¿Cómo instalo Rastro?
                <Plus />
              </summary>
              <p>
                Descarga el instalador y ejecútalo con tu usuario. No necesitas
                permisos de administrador. Windows puede mostrar un aviso porque
                el instalador aún no está firmado. La versión de Microsoft Store
                está en preparación.
              </p>
            </details>
            <details>
              <summary>
                ¿Mis archivos salen del equipo?
                <Plus />
              </summary>
              <p>
                El índice se crea en tu equipo. Rastro consulta GitHub para
                detectar actualizaciones y puedes desactivar esa consulta en
                Ajustes. <a href="./privacidad.html">Política de privacidad</a>
              </p>
            </details>
            <details>
              <summary>
                ¿Puedo seguir usando el Explorador de Windows?
                <Plus />
              </summary>
              <p>
                Sí. Elige qué programa abre tus carpetas en Ajustes. También
                puedes quitar Rastro desde Aplicaciones instaladas.
              </p>
            </details>
            <details id="code-signing" lang="en">
              <summary>
                Code signing policy
                <Plus />
              </summary>
              <p>
                Current releases are not signed. Download Rastro only from this page or
                from its GitHub releases.
              </p>
              <p>
                Author, reviewer and approver —{" "}
                <a href="https://github.com/MLA-ex3tav">MLA-ex3tav</a>.{" "}
                <a href={repo + "/blob/main/LICENSE"}>MIT license</a>.
              </p>
              <p>
                Rastro does not send your files, file names or searches
                anywhere. You can disable GitHub update checks in Settings.{" "}
                <a href="./privacidad.html">Privacy policy</a> ·{" "}
                <a href={support}>Support</a>.
              </p>
            </details>
          </div>
        </section>
        <div className="closing">
          <h2>Explora con Rastro.</h2>
          <Install />
        </div>
      </main>
      <footer className="wrap">
        <Brand />
        <a href="./privacidad.html">Privacidad</a>
        <a href={support}>
          Soporte <ArrowUpRight size={16} />
        </a>
        <a href={repo + "/releases"}>
          Todas las versiones <ArrowUpRight size={16} />
        </a>
      </footer>
    </>
  );
}
