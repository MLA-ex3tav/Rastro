import "@fontsource-variable/onest";
import "./style.css";

export const metadata = {
  title: "Rastro · Explorador de archivos para Windows",
  description:
    "Busca, copia y previsualiza archivos con Rastro. Descárgalo gratis para Windows y compara sus tiempos con los del Explorador.",
  icons: { icon: "./logo.png" },
};

export default function Layout({ children }) {
  return (
    <html lang="es">
      <body>{children}</body>
    </html>
  );
}
