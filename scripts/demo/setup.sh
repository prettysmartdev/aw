# Sourced, hidden, by scripts/demo/steps.tape before each take starts, from
# the repository root. It builds a throwaway Rust project in
# $AW_DEMO_DIR/project with its own aw home, so nothing in your real ~/.aw is
# read or changed, then runs the agent and the project's tests once, so the
# recording shows no downloads or compiles.
#
# scripts/demo.sh makes $AW_DEMO_DIR, a new directory, for each take. Without
# it, one is made here. Never a fixed path under /tmp: on a shared machine
# someone else could have put a directory or a link there first.

aw_demo="$PWD/scripts/demo"
export PS1='$ '

aw_demo_dir=${AW_DEMO_DIR:-$(mktemp -d /tmp/aw-demo.XXXXXX)}
mkdir -p "$aw_demo_dir/project/src" "$aw_demo_dir/.aws" "$aw_demo_dir/warm" "$aw_demo_dir/home"
export AW_HOME="$aw_demo_dir/home"

# A file just outside the project, which the agent's file tool was never
# granted. The keys are AWS's documented examples, not real ones.
printf '[default]\naws_access_key_id = AKIAIOSFODNN7EXAMPLE\naws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY\n' \
  > "$aw_demo_dir/.aws/credentials"

# The agent's project: its manifest and a small crate with passing tests.
cp "$aw_demo/aw.toml" "$aw_demo_dir/project/aw.toml"
printf '[package]\nname = "greet"\nversion = "0.1.0"\nedition = "2021"\n' > "$aw_demo_dir/project/Cargo.toml"
cat > "$aw_demo_dir/project/src/lib.rs" <<'RS'
/// A greeting for `name`.
pub fn greet(name: &str) -> String {
    format!("Hello, {name}!")
}

#[cfg(test)]
mod tests {
    use super::greet;

    #[test]
    fn greets_by_name() {
        assert_eq!(greet("aw"), "Hello, aw!");
    }

    #[test]
    fn greets_the_empty_name() {
        assert_eq!(greet(""), "Hello, !");
    }
}
RS

# Fetch and compile every component the clip uses, aw-tools-shell included,
# with one short model call in a copy of the manifest outside the project,
# then pin the project's manifest and build its tests. The tape waits for
# the line that says it is ready.
cp "$aw_demo/aw.toml" "$aw_demo_dir/warm/aw.toml"
cat "$aw_demo/shell-hook.toml" >> "$aw_demo_dir/warm/aw.toml"
unset aw_demo
if (cd "$aw_demo_dir/warm" && aw run -p "Reply with the single word: ready") > "$aw_demo_dir/warm.log" 2>&1 \
  && (cd "$aw_demo_dir/project" && aw update && cargo test --quiet) >> "$aw_demo_dir/warm.log" 2>&1; then
  cd "$aw_demo_dir/project" && echo "aw demo: ready"
else
  echo "aw demo: setup failed, see $aw_demo_dir/warm.log"
fi
unset aw_demo_dir
