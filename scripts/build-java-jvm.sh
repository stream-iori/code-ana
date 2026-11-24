#!/usr/bin/env bash
set -euo pipefail
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
set +u
source "$HOME/.sdkman/bin/sdkman-init.sh"
cd "$repo_root/lang-java-adaptor"
source "$repo_root/scripts/java-build-env.sh"
set -u
select_java_compilers
# Clean reactor modules, keeping the independently sealed native SDK in parent target/.
mvn -q -pl analysis-core,framework-lombok,framework-spring,framework-sofa,java-bridge,jvm-runner \
  -Djava8.home="$java8_home" -Djava17.home="$java17_home" -Djava25.home="$java25_home" "$@" clean package
python3 "$repo_root/scripts/check-java-package.py" jvm
"$repo_root/scripts/build-java-maven.sh" "$PWD/target/jvm"
python3 "$repo_root/scripts/java-jvm-manifest.py" "$PWD"
python3 "$repo_root/scripts/check-java-migration.py"
