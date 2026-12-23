#!/usr/bin/env bash
set -euo pipefail
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"
from_build=false
package_dir="$repo_root/dist/codeana-java-$(uname -s)-$(uname -m)"
custom_output=false
while (($#)); do
  case "$1" in
    --from-build) from_build=true; shift ;;
    --output)
      if (($# < 2)); then echo "--output requires a new directory" >&2; exit 2; fi
      package_dir="$2"; custom_output=true; shift 2 ;;
    *) echo "Unknown option: $1" >&2; exit 2 ;;
  esac
done
if [[ "$(uname -s)" != Darwin ]]; then
  echo "Java release packaging currently supports macOS only" >&2
  exit 1
fi
if [[ "$from_build" == false ]]; then
  cargo build --release --locked --workspace
  "$repo_root/scripts/build-java-native.sh"
fi
# Never package mixed SDK binaries or old files left by a previous package.
python3 - "$repo_root/lang-java-adaptor/target" <<'VERIFY'
import hashlib,json,pathlib,subprocess,sys
root=pathlib.Path(sys.argv[1]).resolve()
from scripts.sdk_manifest import load_manifest, java
manifest=load_manifest(root/'native/manifest.json')
identity=java(manifest, 'native')
for name in ('native/libcodeana_java.dylib', *identity['compiler_bridges'].values(), 'maven-input-worker.jar'):
    path=root/name
    assert path.resolve().is_relative_to(root), 'NATIVE_ARTIFACT_PATH'
    assert hashlib.sha256(path.read_bytes()).hexdigest()==manifest['files'][name], 'NATIVE_BUILD_CHECKSUM: '+name
worker=root.parent.parent/'target/release/codeana-java-worker'
versions=json.loads(subprocess.check_output([str(worker),str(root/'native/libcodeana_java.dylib'),
                                            '--runtime-info'],text=True,timeout=15))
assert versions==dict(worker_protocol=manifest['worker_protocol'],graph_model_version=manifest['graph_model_version'],adapter=manifest['adapter'],
                      analysis_request=identity['analysis_request'],abi=identity['runtime']['abi'],backend='native'), 'PACKAGE_WORKER_PROTOCOL_MISMATCH'
VERIFY
if [[ "$custom_output" == true && -e "$package_dir" ]]; then
  echo "Package output already exists: $package_dir" >&2; exit 2
fi
if [[ "$custom_output" == false ]]; then rm -rf "$package_dir"; fi
mkdir -p "$package_dir/bin" "$package_dir/lib/java/native" "$package_dir/include" "$package_dir/fixtures"
for binary in codeana-cli codeana-daemon codeana-java-worker codeana-rust-worker codeana-export-java-inputs; do
  cp "target/release/$binary" "$package_dir/bin/"
done
cp lang-java-adaptor/target/native/libcodeana_java.dylib lang-java-adaptor/target/native/manifest.json "$package_dir/lib/java/native/"
cp lang-java-adaptor/target/compiler-bridge{,17,25}.jar "$package_dir/lib/java/"
cp lang-java-adaptor/target/maven-input-worker.jar "$package_dir/lib/java/"
cp lang-java-adaptor/target/native/*.h "$package_dir/include/"
cp scripts/export-rust-inputs.py "$package_dir/bin/codeana-export-rust-inputs"
chmod +x "$package_dir/bin/codeana-export-rust-inputs"
cp -R docs "$package_dir/docs"
cp -R lang-java-adaptor/licenses "$package_dir/licenses"
python3 - "$package_dir" <<'DOCS'
import pathlib,sys
root=pathlib.Path(sys.argv[1])
text=(root/'docs/java-package.md').read_text()
for page in ('configuration.md', 'contracts.md', 'current-state.md', 'delivery.md'):
    text = text.replace(f']({page}', f'](docs/{page}')
(root/'README.md').write_text(text)
DOCS
cp -R tests/fixtures/java-native/base "$package_dir/fixtures/"
cp -R tests/fixtures/java-native/java17 "$package_dir/fixtures/"
cp -R tests/fixtures/java-native/java25 "$package_dir/fixtures/"
cp -R lang-java-adaptor/fixtures/comment-indexing "$package_dir/fixtures/"
cp -R fixtures/rust "$package_dir/fixtures/"
python3 - "$package_dir" <<'PY'
import hashlib,json,pathlib,sys
root=pathlib.Path(sys.argv[1])
from scripts.sdk_manifest import load_manifest, java
native=load_manifest(root/'lib/java/native/manifest.json')
java(native, 'native')
metadata=dict(package='codeana-java',sdk_schema=native['version'],sdk_manifest='lib/java/native/manifest.json',
    worker_protocol=native['worker_protocol'],graph_model_version=native['graph_model_version'],backend=native['backend'],
    graph_schema=native['graph_schema'],graph_encoding=native['graph_encoding'],
    toolchain='externally registered SDKMAN Java 8/17/25')
(root/'manifest.json').write_text(json.dumps(metadata,indent=2)+'\n')
files=sorted(p for p in root.rglob('*') if p.is_file() and p.name!='SHA256SUMS')
(root/'SHA256SUMS').write_text(''.join(hashlib.sha256(p.read_bytes()).hexdigest()+'  '+str(p.relative_to(root))+'\n' for p in files))
PY
printf '%s\n' "$package_dir"
