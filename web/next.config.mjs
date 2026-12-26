import { copyFileSync, mkdirSync, cpSync } from "node:fs";
import { networkInterfaces } from "node:os";
import { generateLandscape } from "./landscape.mjs";

mkdirSync("public", { recursive: true });
for (const name of ["logo.png", "captura.png", "privacidad.html"]) {
  copyFileSync(name, "public/" + name);
}
cpSync("media", "public/media", { recursive: true });
generateLandscape();

export default {
  // Permit the dev server's own LAN addresses, not other hosts on the network.
  allowedDevOrigins: Object.values(networkInterfaces())
    .flat()
    .filter(
      (entry) =>
        entry?.family === "IPv4" &&
        !entry.internal &&
        /^(?:10\.|192\.168\.|172\.(?:1[6-9]|2\d|3[01])\.)/.test(entry.address),
    )
    .map(({ address }) => address),
  output: "export",
  basePath: process.env.NEXT_PUBLIC_BASE_PATH || "",
  devIndicators: false,
  experimental: { cpus: 2 },
};
