// The npm version comes from the workspace version in the root Cargo.toml.
//
//   node scripts/sync-version.mjs            write it into package.json (and npm/*/package.json)
//   node scripts/sync-version.mjs --check    exit 1 if any of them differ
//   node scripts/sync-version.mjs --release  also point optionalDependencies at the
//                                            per-platform packages in npm/ (for packing)
//
// After changing the version, run `npm run build:native`: the generated loader
// in native/ checks it too.
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const cargo = readFileSync(join(root, "..", "Cargo.toml"), "utf8");
const section = cargo.split(/^\[workspace\.package\]$/m)[1]?.split(/^\[/m)[0] ?? "";
const version = /^version\s*=\s*"([^"]+)"/m.exec(section)?.[1];
if (!version) {
  console.error("no [workspace.package] version in Cargo.toml");
  process.exit(1);
}

const check = process.argv.includes("--check");
const release = process.argv.includes("--release");

const npmDir = join(root, "npm");
const platformDirs = existsSync(npmDir) ? readdirSync(npmDir).map((d) => join(npmDir, d)) : [];
const files = [
  join(root, "package.json"),
  join(root, "package-lock.json"),
  ...platformDirs.map((d) => join(d, "package.json")).filter(existsSync),
];

const loader = join(root, "native", "index.js");
let bad = 0;
for (const file of files) {
  const pkg = JSON.parse(readFileSync(file, "utf8"));
  if (pkg.version === version && (!release || file !== files[0])) continue;
  if (check) {
    console.error(`${file}: version ${pkg.version}, but Cargo.toml has ${version}`);
    bad += 1;
    continue;
  }
  pkg.version = version;
  if (pkg.packages?.[""]) pkg.packages[""].version = version; // package-lock.json
  if (release && file === files[0]) {
    pkg.optionalDependencies = Object.fromEntries(
      platformDirs
        .map((d) => JSON.parse(readFileSync(join(d, "package.json"), "utf8")).name)
        .sort()
        .map((name) => [name, version]),
    );
  }
  writeFileSync(file, JSON.stringify(pkg, null, 2) + "\n");
  console.log(`${file}: ${version}`);
}
if (check && existsSync(loader) && !readFileSync(loader, "utf8").includes(`'${version}'`)) {
  console.error(`${loader} was generated for another version; run npm run build:native`);
  bad += 1;
}
process.exit(bad ? 1 : 0);
