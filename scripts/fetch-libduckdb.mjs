// Tauri needs libduckdb on disk before the Rust build starts, and a binary this
// size does not belong in git. Only the architecture being built is kept: the
// release archive is universal, and the app has no use for the other half. Keep DUCKDB_VERSION in step with the duckdb crate in core/Cargo.toml.
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const DUCKDB_VERSION = "v2.0.0";
const url = `https://install.duckdb.org/${DUCKDB_VERSION}/duckdb-shared-libs-osx-universal.tar.gz`;
const resources = join(dirname(fileURLToPath(import.meta.url)), "../src-tauri/resources");

if (process.platform === "darwin" && !existsSync(join(resources, "libduckdb.dylib"))) {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url} returned ${response.status}`);
  const folder = mkdtempSync(join(tmpdir(), "quackpad-libduckdb-"));
  try {
    const archive = join(folder, "libs.tar.gz");
    writeFileSync(archive, Buffer.from(await response.arrayBuffer()));
    execFileSync("tar", ["-xzf", archive, "-C", folder, "libduckdb.dylib"]);
    const arch = process.arch === "arm64" ? "arm64" : "x86_64";
    execFileSync("lipo", [join(folder, "libduckdb.dylib"), "-thin", arch, "-output", join(resources, "libduckdb.dylib")]);
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
}
