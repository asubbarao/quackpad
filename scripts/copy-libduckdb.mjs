// The libduckdb-sys build script downloads libduckdb into target/duckdb-download.
// Tauri bundles it from src-tauri/resources, so copy it there before bundling
// instead of keeping a 57 MB binary in git.
import { copyFileSync, globSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const [source, ...others] = globSync("target/duckdb-download/*/*/libduckdb.dylib", { cwd: root });
if (!source) throw new Error("libduckdb.dylib not found under target/duckdb-download; run the cargo build first");
if (others.length) throw new Error(`more than one libduckdb.dylib to bundle: ${[source, ...others].join(", ")}`);
copyFileSync(join(root, source), join(root, "src-tauri/resources/libduckdb.dylib"));
