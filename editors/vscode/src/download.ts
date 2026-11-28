import * as fs from "fs";
import * as https from "https";
import * as path from "path";
import * as vscode from "vscode";

import { releaseAssetName } from "./parse";

const RELEASES_API = "https://api.github.com/repos/Brun0-V/open-nexys/releases/latest";

function get(url: string, redirects = 5): Promise<Buffer> {
  return new Promise((resolve, reject) => {
    const req = https.get(
      url,
      { headers: { "User-Agent": "open-nexys-vscode", Accept: "application/octet-stream, application/json" } },
      (res) => {
        const status = res.statusCode ?? 0;
        if (status >= 300 && status < 400 && res.headers.location && redirects > 0) {
          res.resume();
          get(new URL(res.headers.location, url).toString(), redirects - 1).then(resolve, reject);
          return;
        }
        if (status !== 200) {
          res.resume();
          reject(new Error(`HTTP ${status} for ${url}`));
          return;
        }
        const chunks: Buffer[] = [];
        res.on("data", (c: Buffer) => chunks.push(c));
        res.on("end", () => resolve(Buffer.concat(chunks)));
        res.on("error", reject);
      },
    );
    req.on("error", reject);
    req.setTimeout(60000, () => req.destroy(new Error("timed out")));
  });
}

interface Release {
  tag_name: string;
  assets: { name: string; browser_download_url: string }[];
}

/** Download the CLI for this platform from the latest GitHub release into `target`. */
export async function downloadCli(target: string): Promise<string> {
  const name = releaseAssetName(process.platform, process.arch);
  if (!name) {
    throw new Error(
      `no prebuilt open-nexys for ${process.platform}/${process.arch}; build it from source (cargo install --path crates/open-nexys-cli)`,
    );
  }
  return vscode.window.withProgress(
    { location: vscode.ProgressLocation.Notification, title: "Open Nexys: downloading the open-nexys CLI" },
    async (progress) => {
      const release = JSON.parse((await get(RELEASES_API)).toString("utf8")) as Release;
      const asset = release.assets.find((a) => a.name === name);
      if (!asset) {
        throw new Error(`release ${release.tag_name} has no ${name}`);
      }
      progress.report({ message: `${release.tag_name}…` });
      const data = await get(asset.browser_download_url);
      fs.mkdirSync(path.dirname(target), { recursive: true });
      const tmp = `${target}.download`;
      fs.writeFileSync(tmp, data, { mode: 0o755 });
      fs.renameSync(tmp, target);
      return release.tag_name;
    },
  );
}
