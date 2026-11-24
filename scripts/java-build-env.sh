#!/usr/bin/env bash
# Sourced after SDKMAN initialization, from lang-java-adaptor.
# Explicit developer selection only; no automatic toolchain fallback.
if [[ -n "${CODEANA_BUILD_JAVA_HOME:-}" ]]; then
  [[ -x "$CODEANA_BUILD_JAVA_HOME/bin/java" ]] || { echo "CODEANA_BUILD_JAVA_HOME must contain bin/java" >&2; return 1; }
  export JAVA_HOME="$CODEANA_BUILD_JAVA_HOME"
  export PATH="$JAVA_HOME/bin:$PATH"
  echo "Explicit development build JDK: $JAVA_HOME" >&2
else
  sdk env
fi

select_java_compilers() {
  java8_home="$(CODEANA_JAVA8_HOME="${CODEANA_JAVA8_HOME:-$HOME/.sdkman/candidates/java/8.0.492-zulu}" python3 "$repo_root/scripts/resolve-sdkman-java.py" 8)" || return
  java17_home="$(python3 "$repo_root/scripts/resolve-sdkman-java.py" 17)" || return
  java25_home="$(CODEANA_JAVA25_HOME="${CODEANA_JAVA25_HOME:-$JAVA_HOME}" python3 "$repo_root/scripts/resolve-sdkman-java.py" 25)" || return
  export ANATOMIST_TEST_JDK_8="$java8_home"
  export ANATOMIST_TEST_JDK_17="$java17_home"
  export ANATOMIST_TEST_JDK_25="$java25_home"
}
