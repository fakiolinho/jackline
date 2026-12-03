// Run every example in examples/ with tsx; fail if any fails. Build first
// (`npm run build`): the examples import the package by name.
import { spawnSync } from "node:child_process";
import { readdirSync } from "node:fs";

for (const file of readdirSync("examples")
  .filter((f) => f.endsWith(".ts"))
  .sort()) {
  console.log(`== examples/${file}`);
  const proc = spawnSync(process.execPath, ["--import", "tsx", `examples/${file}`], { stdio: "inherit" });
  if (proc.status !== 0) {
    console.error(`examples/${file} failed with exit code ${proc.status}`);
    process.exit(1);
  }
}
