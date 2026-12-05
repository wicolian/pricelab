#!/usr/bin/env bash
# the sdk packages as a registry would see them: each is named after decision 11
# and is open source under apache-2.0 (decision 1, see LICENSING.md). reads the
# real manifests and the real npm and python package builds. publishes nothing.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
fail=0
bad() { echo "sdk package check: $*"; fail=1; }
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

dirs=(sdk/rust/pricelab-sdk sdk/rust/pricelab-402 sdk/typescript sdk/python)
for d in "${dirs[@]}"; do
  if [ ! -f "$d/LICENSE-APACHE" ]; then bad "$d has no LICENSE-APACHE"; continue; fi
  head -c 300 "$d/LICENSE-APACHE" | grep -q 'Version 2.0, January 2004' || bad "$d/LICENSE-APACHE is not the apache 2.0 text"
  cmp -s "$d/LICENSE-APACHE" "${dirs[0]}/LICENSE-APACHE" || bad "$d/LICENSE-APACHE differs from ${dirs[0]}/LICENSE-APACHE"
  [ ! -e "$d/LICENSE" ] || bad "$d still ships the closed LICENSE"
done

# rust: name and licence as cargo publishes them
python3 - "$@" <<'PY' || fail=1
import sys, tomllib
want = {"sdk/rust/pricelab-sdk": "pricelab", "sdk/rust/pricelab-402": "pricelab-402"}
ok = True
for d, name in want.items():
    p = tomllib.load(open(f"{d}/Cargo.toml", "rb"))["package"]
    if p.get("name") != name: print(f"sdk package check: {d} is named {p.get('name')!r}, want {name!r}"); ok = False
    if p.get("license") != "Apache-2.0": print(f"sdk package check: {d} license is {p.get('license')!r}, want 'Apache-2.0'"); ok = False
    if "license-file" in p: print(f"sdk package check: {d} still has license-file"); ok = False
sys.exit(0 if ok else 1)
PY

# npm: what `npm pack` would put in the tarball (scripts off, so no build)
(cd sdk/typescript && npm pack --dry-run --json --ignore-scripts 2>/dev/null) > "$tmp/npm.json" || bad "npm pack --dry-run failed"
node -e '
const [p] = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"))
const pkg = require("./sdk/typescript/package.json")
const errs = []
if (p.name !== "pricelab") errs.push(`npm name is ${p.name}, want pricelab`)
if (pkg.license !== "Apache-2.0") errs.push(`npm license is ${pkg.license}, want Apache-2.0`)
if (!p.files.some((f) => f.path === "LICENSE-APACHE")) errs.push("npm tarball has no LICENSE-APACHE")
if (p.files.some((f) => f.path === "LICENSE")) errs.push("npm tarball still has the closed LICENSE")
for (const e of errs) console.log("sdk package check: " + e)
process.exit(errs.length ? 1 : 0)
' "$tmp/npm.json" || fail=1

# python: the metadata inside the wheel uv builds
(cd sdk/python && uv build --wheel --quiet --out-dir "$tmp/py") || bad "uv build failed"
python3 - "$tmp/py" <<'PY' || fail=1
import sys, glob, zipfile
whl = glob.glob(f"{sys.argv[1]}/*.whl")
if not whl: print("sdk package check: no wheel built"); sys.exit(1)
z = zipfile.ZipFile(whl[0])
meta = next(n for n in z.namelist() if n.endswith(".dist-info/METADATA"))
head = z.read(meta).decode().split("\n\n", 1)[0].splitlines()
ok = True
for line in ("Name: pricelab", "License-Expression: Apache-2.0", "License-File: LICENSE-APACHE"):
    if line not in head: print(f"sdk package check: wheel METADATA has no {line!r}"); ok = False
if not any(n.endswith(".dist-info/licenses/LICENSE-APACHE") for n in z.namelist()):
    print("sdk package check: wheel has no LICENSE-APACHE"); ok = False
sys.exit(0 if ok else 1)
PY

[ "$fail" = 0 ] && echo "sdk package check: ok"
exit $fail
