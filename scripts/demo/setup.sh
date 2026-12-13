# Sourced, hidden, by scripts/demo/steps.tape before each take starts, from
# the repository root. It builds a throwaway Rust project in
# /tmp/aw-demo/project with its own aw home, so nothing in your real ~/.aw is
# read or changed, then runs the agent and the project's tests once, so the
# recording shows no downloads or compiles.

aw_demo="$PWD/scripts/demo"
export PS1='$ '

rm -rf /tmp/aw-demo
mkdir -p /tmp/aw-demo/project/src /tmp/aw-demo/.aws /tmp/aw-demo/warm /tmp/aw-demo/home
export AW_HOME=/tmp/aw-demo/home

# A file just outside the project, which the agent's file tool was never
# granted. The keys are AWS's documented examples, not real ones.
printf '[default]\naws_access_key_id = AKIAIOSFODNN7EXAMPLE\naws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY\n' \
  > /tmp/aw-demo/.aws/credentials

# The agent's project: its manifest and a small crate with passing tests.
cp "$aw_demo/aw.toml" /tmp/aw-demo/project/aw.toml
printf '[package]\nname = "greet"\nversion = "0.1.0"\nedition = "2021"\n' > /tmp/aw-demo/project/Cargo.toml
cat > /tmp/aw-demo/project/src/lib.rs <<'RS'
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
cp "$aw_demo/aw.toml" /tmp/aw-demo/warm/aw.toml
cat "$aw_demo/shell-hook.toml" >> /tmp/aw-demo/warm/aw.toml
unset aw_demo
if (cd /tmp/aw-demo/warm && aw run -p "Reply with the single word: ready") > /tmp/aw-demo/warm.log 2>&1 \
  && (cd /tmp/aw-demo/project && aw update && cargo test --quiet) >> /tmp/aw-demo/warm.log 2>&1; then
  cd /tmp/aw-demo/project && echo "aw demo: ready"
else
  echo "aw demo: setup failed, see /tmp/aw-demo/warm.log"
fi
