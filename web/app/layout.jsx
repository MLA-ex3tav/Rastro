import "@fontsource-variable/onest";
import "./style.css";

export const metadata = {
  title: "Rastro · Explorador de archivos para Windows",
  description:
    "Busca, copia y previsualiza archivos con Rastro. Descárgalo gratis para Windows y compara sus tiempos con los del Explorador.",
  icons: { icon: "./logo.png" },
  openGraph: {
    title: "Rastro · Explorador de archivos para Windows",
    description: "Explorador de archivos rápido, gratis y de código abierto.",
    url: "https://mla-ex3tav.github.io/Rastro/",
    type: "website",
    locale: "es_ES",
    images: [
      {
        url: "https://mla-ex3tav.github.io/Rastro/media/portada.png",
        width: 1280,
        height: 640,
        alt: "Rastro con la vista previa de una foto",
      },
    ],
  },
  twitter: { card: "summary_large_image" },
};

export default function Layout({ children }) {
  return (
    <html lang="es">
      <body>{children}</body>
    </html>
  );
}
