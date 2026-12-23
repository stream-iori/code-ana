#!/usr/bin/env bash
set -euo pipefail
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
native_gc="${CODEANA_NATIVE_GC:-G1}"
case "$native_gc" in serial|G1) ;; *) echo "CODEANA_NATIVE_GC must be serial or G1" >&2; exit 2;; esac
native_monitoring="${CODEANA_NATIVE_MONITORING:-}"
case "$native_monitoring" in ""|jfr) ;; *) echo "CODEANA_NATIVE_MONITORING must be empty or jfr" >&2; exit 2;; esac
# Construction can be exercised before complete migration acceptance is sealed.
# The default still requires the accepted JVM proof; build-only never certifies it.
if [[ "${1:-}" == --build-only ]]; then
  shift
  export CODEANA_NATIVE_BUILD_MODE=build-only
  echo "Building development Native bundle; complete migration acceptance is not certified."
else
  python3 "$repo_root/scripts/check-java-jvm-acceptance.py"
  export CODEANA_NATIVE_BUILD_MODE=verified-jvm
fi
set +u
source "$HOME/.sdkman/bin/sdkman-init.sh"
cd "$repo_root/lang-java-adaptor"
source "$repo_root/scripts/java-build-env.sh"
set -u
select_java_compilers
# Keep the independently verified JVM runner and the previous installed bundle intact.
mvn -q -Pnative -pl analysis-core,framework-lombok,framework-spring,framework-sofa,java-bridge,native-bridge -Djava8.home="$java8_home" -Djava17.home="$java17_home" -Djava25.home="$java25_home" "$@" clean package
python3 "$repo_root/scripts/check-java-package.py" native
"$repo_root/scripts/build-java-maven.sh"
mkdir -p target/native
cp analysis-core/target/classes/META-INF/anatomist/javac-worker.jar target/compiler-bridge.jar
cp analysis-core/target/classes/META-INF/anatomist/javac-worker17.jar target/compiler-bridge17.jar
cp analysis-core/target/classes/META-INF/anatomist/javac-worker25.jar target/compiler-bridge25.jar
python3 - <<'PY'
import pathlib,zipfile,struct
with zipfile.ZipFile('target/compiler-bridge.jar') as jar:
    for name in jar.namelist():
        if name.endswith('.class'):
            assert struct.unpack('>H',jar.read(name)[6:8])[0]==52, name
PY
native_temp="$(mktemp -d "$PWD/target/native/.build-XXXXXX")"
trap 'rm -rf "$native_temp"' EXIT
export TMPDIR="$native_temp"
bash "$repo_root/scripts/build-java-completion.sh" "$native_temp"
# Bash 3.2 treats an empty array as unset under set -u. Keep the command
# nonempty and append optional monitoring only when it is requested.
native_command=("$JAVA_HOME/bin/native-image" --shared "--gc=$native_gc")
[[ "$native_monitoring" != jfr ]] || native_command+=(--enable-monitoring=jfr)
native_command+=(-R:MaxHeapSize=256m \
  "-J-Dcodeana.completion.library=$native_temp" \
  "-J-Djava.io.tmpdir=$native_temp" "-H:TempDirectory=$native_temp" \
  -H:IncludeResources='META-INF/anatomist/javac-worker.jar' \
  -H:IncludeResources='META-INF/anatomist/javac-worker17.jar' \
  -H:IncludeResources='META-INF/anatomist/javac-worker25.jar' \
  --native-compiler-options=-save-temps=obj \
  -cp native-bridge/target/native-bridge-0.1.0.jar \
  -o "$native_temp/libcodeana_java")
"${native_command[@]}"
# A running worker may still map the previous signed library. Replace its inode only
# after linking finishes; overwriting mapped code can terminate a macOS process.
native_suffix=so
[[ "$(uname -s)" == Darwin ]] && native_suffix=dylib
mv "$native_temp/libcodeana_java.$native_suffix" "$PWD/target/native/libcodeana_java.$native_suffix"
for native_header in "$native_temp"/*.h; do
  [[ -f "$native_header" ]] && mv "$native_header" "$PWD/target/native/"
done
python3 "$repo_root/scripts/java-adaptor-manifest.py" "$PWD/target"
if [[ "$CODEANA_NATIVE_BUILD_MODE" == verified-jvm ]]; then
  python3 "$repo_root/scripts/check-java-jvm-acceptance.py" --seal-native "$PWD/target/native/manifest.json"
fi
