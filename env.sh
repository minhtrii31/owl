# source env.sh: use the Rust toolchain inside this folder and keep every temp file and cache here too.
if [ -n "${ZSH_VERSION:-}" ]; then
  _owl="${${(%):-%x}:A:h}"
else
  _owl="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
fi
export RUSTUP_HOME="$_owl/.toolchain/rustup" CARGO_HOME="$_owl/.toolchain/cargo"
case ":$PATH:" in *":$CARGO_HOME/bin:"*) ;; *) export PATH="$CARGO_HOME/bin:$PATH" ;; esac
export MACOSX_DEPLOYMENT_TARGET=27.0
export TMPDIR="$_owl/target/tmp" CLANG_MODULE_CACHE_PATH="$_owl/target/clang-modules"
mkdir -p "$TMPDIR" "$CLANG_MODULE_CACHE_PATH"
unset _owl
