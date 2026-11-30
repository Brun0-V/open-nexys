// Render ../../assets/icon.svg to the GUI's window icon (assets/icon-256.png) and the
// Windows executable icon (assets/icon.ico, PNG-compressed entries at 16-256 px).
// Run from editors/vscode after `npm ci`:  node scripts/app-icons.mjs
import { readFileSync, writeFileSync } from "node:fs";
import { Resvg } from "@resvg/resvg-js";

const assets = new URL("../../../assets/", import.meta.url);
const svg = readFileSync(new URL("icon.svg", assets), "utf8");
const render = (size) => new Resvg(svg, { fitTo: { mode: "width", value: size } }).render().asPng();

writeFileSync(new URL("icon-256.png", assets), render(256));

const sizes = [16, 24, 32, 48, 64, 128, 256];
const images = sizes.map(render);
const header = Buffer.alloc(6 + 16 * sizes.length);
header.writeUInt16LE(0, 0); // reserved
header.writeUInt16LE(1, 2); // type: icon
header.writeUInt16LE(sizes.length, 4);
let offset = header.length;
sizes.forEach((size, i) => {
  const e = 6 + 16 * i;
  header.writeUInt8(size === 256 ? 0 : size, e); // width (0 means 256)
  header.writeUInt8(size === 256 ? 0 : size, e + 1); // height
  header.writeUInt8(0, e + 2); // palette colours
  header.writeUInt8(0, e + 3); // reserved
  header.writeUInt16LE(1, e + 4); // colour planes
  header.writeUInt16LE(32, e + 6); // bits per pixel
  header.writeUInt32LE(images[i].length, e + 8);
  header.writeUInt32LE(offset, e + 12);
  offset += images[i].length;
});
writeFileSync(new URL("icon.ico", assets), Buffer.concat([header, ...images]));
console.log("assets/icon-256.png, assets/icon.ico written");
