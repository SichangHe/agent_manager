#!/bin/sh
# Install amh on this machine from the latest GitHub build and write its machine settings; safe to run again (it never overwrites settings).
#   curl -fsSL https://github.com/SichangHe/agent_manager/releases/download/latest/install.sh | sh
# Several hosts at once: scripts/setup-machines. Optional environment: ZULIP_BOT_EMAIL and ZULIP_BOT_API_KEY (this machine's Zulip bot), AMH_WORK_LOGS (default ~/amh_work_logs), AMH_CONFIG_URL (shared settings to fetch; without it a commented example is written), AMH_BIN_DIR (default ~/.local/bin).
# Docs: docs/using/machine-setup.md.
set -eu
repo=SichangHe/agent_manager
command -v omnigent >/dev/null 2>&1 || echo "note: no omnigent on PATH. amh runs agents through it; install it and run: omnigent start (https://github.com/omnigent-ai/omnigent)" >&2
arch=$(uname -m)
# A shell under Rosetta reports x86_64 on an Apple chip; the chip itself says whether arm64 runs natively.
[ "$(uname -s)" = Darwin ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ] && arch=arm64
case "$(uname -s)-$arch" in
    Darwin-arm64) target=aarch64-apple-darwin ;;
    Darwin-x86_64) target=x86_64-apple-darwin ;;
    Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
    *) echo "amh install: no build for $(uname -s) $(uname -m); build from source: cargo build --release" >&2; exit 1 ;;
esac
bin_dir=${AMH_BIN_DIR:-$HOME/.local/bin}
mkdir -p "$bin_dir"
curl -fsSL "https://github.com/$repo/releases/download/latest/amh-$target" -o "$bin_dir/amh.new"
chmod 755 "$bin_dir/amh.new"
# On Ubuntu 20.04 the build fails to load (libssl.so.3, glibc), and installing over a working wrapper would break amh.
# A build that does not start here never replaces what is installed; an existing script (a wrapper) is kept unless AMH_REPLACE_WRAPPER=1.
if ! "$bin_dir/amh.new" --help >/dev/null 2>"$bin_dir/amh.new.err"; then
    echo "amh install: the $target build does not run here, so $bin_dir/amh was left as it was:" >&2
    head -3 "$bin_dir/amh.new.err" >&2
    rm -f "$bin_dir/amh.new" "$bin_dir/amh.new.err"
    echo "build from source instead (cargo build --release) or use a wrapper; settings below are still written" >&2
elif [ -f "$bin_dir/amh" ] && head -c 2 "$bin_dir/amh" | grep -q '^#!' && [ "${AMH_REPLACE_WRAPPER:-}" != 1 ]; then
    rm -f "$bin_dir/amh.new" "$bin_dir/amh.new.err"
    echo "kept the existing wrapper $bin_dir/amh (AMH_REPLACE_WRAPPER=1 replaces it)"
else
    rm -f "$bin_dir/amh.new.err"
    mv "$bin_dir/amh.new" "$bin_dir/amh"
    echo "installed $bin_dir/amh ($target)"
fi

state=${AMH_STATE_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/amh}
mkdir -p "$state"
chmod 700 "$state"
if [ ! -f "$state/zulip.env" ] && [ -n "${ZULIP_BOT_EMAIL:-}" ] && [ -n "${ZULIP_BOT_API_KEY:-}" ]; then
    umask 077
    printf 'ZULIP_SITE=%s\nZULIP_BOT_EMAIL=%s\nZULIP_BOT_API_KEY=%s\n' \
        "${ZULIP_SITE:-https://${ZULIP_BOT_EMAIL#*@}}" "$ZULIP_BOT_EMAIL" "$ZULIP_BOT_API_KEY" > "$state/zulip.env"
    echo "wrote $state/zulip.env"
fi
if [ ! -f "$state/env.toml" ]; then
    work_logs=${AMH_WORK_LOGS:-$HOME/amh_work_logs}
    mkdir -p "$work_logs"
    printf '# This machine only; never committed. Docs: docs/using/settings.md\nwork_logs = "%s"\n' "$work_logs" > "$state/env.toml"
    chmod 600 "$state/env.toml"
    echo "wrote $state/env.toml"
fi
if [ -f "$state/zulip.env" ] && ! grep -q 'env_file' "$state/env.toml"; then
    if grep -q '^\[zulip\]' "$state/env.toml"; then
        echo "add to [zulip] in $state/env.toml: env_file = \"$state/zulip.env\"" >&2
    else
        printf '\n[zulip]\nenv_file = "%s/zulip.env"\n' "$state" >> "$state/env.toml"
    fi
fi

# The shared settings: fetched only when asked, so nobody gets another person's managers, Zulip bot and mail routes.
config=${AMH_CFG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/amh}/config.toml
if [ ! -f "$config" ]; then
    mkdir -p "$(dirname "$config")"
    if [ -n "${AMH_CONFIG_URL:-}" ]; then
        curl -fsSL "$AMH_CONFIG_URL" -o "$config.new"
        mv "$config.new" "$config"
        echo "fetched $config"
    else
        cat > "$config" <<'EOF'
# Settings of amh for all your machines; those of one machine are in env.toml in its state folder. Check them: amh settings check
# Agents need [instructions]; every other line is optional: remove the `#` of what you need.

[instructions]             # commands that print what each kind of new agent reads first; replace them with your own
worker = "echo 'Read `amh --help`.'"
manager = "echo 'Read `amh --help`. You manage other agents.'"
main_manager = "echo 'Read `amh --help`. You manage other managers.'"

# [launch]
# tool = "claude"          # or codex, cursor, antigravity

# [role.reviewer]          # a role of your own: these agents also read what the command prints; in env.toml: on that machine only
# tasks = "review_*, main_manager"
# instructions = "cat ~/reviewer.md"

# [launch.claude]          # what new agents run
# model = "claude-opus-5-6"
# effort = "high"

# [human]
# transport = "zulip"      # agents write to you in Zulip, and you answer there

# [zulip]                  # the login of the bot is in zulip.env in the state folder
# human_id = 1             # your own numeric Zulip user ID
# stream_id = 1            # ID of a private channel with only you and the bot: one topic per agent
EOF
        echo "wrote $config (an example; put your own commands under [instructions])"
    fi
fi
# The watcher runs as a user service (Linux with systemd), but only when there is an amh that starts: systemd would restart a missing one for ever.
# It names amh by its full path: the PATH of a login `sh` may lack $bin_dir when the user sets PATH in ~/.zshrc or ~/.bashrc.
# A login shell starts it, so a per-host XDG_STATE_HOME set in the shell profile (hosts sharing one home) applies.
unit_dir=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
if ! "$bin_dir/amh" --help >/dev/null 2>&1; then
    echo "no working $bin_dir/amh: the background service is not set up; run this again once there is one" >&2
else
if [ "$(uname -s)" = Linux ] && command -v systemctl >/dev/null 2>&1 && [ ! -f "$unit_dir/amh-watch.service" ] \
    && [ ! -f "$state/amhd.client" ]; then
    mkdir -p "$unit_dir"
    printf '[Unit]\nDescription=amh watcher: Zulip intake and delivery to agents on this machine\nAfter=network-online.target\n\n[Service]\nExecStart=/bin/sh -lc "exec \\"$0\\" manager watch" "%s"\nRestart=always\nRestartSec=5s\n\n[Install]\nWantedBy=default.target\n' "$bin_dir/amh" > "$unit_dir/amh-watch.service"
    echo "wrote $unit_dir/amh-watch.service"
fi
# A machine on the amh daemon (amhd.service, which conflicts with amh-watch.service) keeps it.
if [ "$(uname -s)" = Linux ] && command -v systemctl >/dev/null 2>&1 && [ ! -f "$state/amhd.client" ] \
    && ! systemctl --user cat amhd.service >/dev/null 2>&1; then
    systemctl --user daemon-reload && systemctl --user enable amh-watch.service && systemctl --user restart amh-watch.service && echo "started amh-watch.service" \
        || echo "could not start amh-watch.service; run: systemctl --user enable --now amh-watch.service" >&2
    loginctl show-user "$(id -un)" -p Linger 2>/dev/null | grep -q yes \
        || echo "the watcher stops when you log out; keep it running: loginctl enable-linger $(id -un) (may need sudo)" >&2
fi
fi
[ -f "$state/zulip.env" ] || echo "no $state/zulip.env: to use Zulip, rerun with ZULIP_BOT_EMAIL=... ZULIP_BOT_API_KEY=... for this machine's bot"
case ":$PATH:" in *":$bin_dir:"*) ;; *) echo "add $bin_dir to PATH" >&2 ;; esac
if [ -n "${AMH_CONFIG_URL:-}" ]; then
    echo "check: echo hello | amh tell agent main_manager.md --from $(hostname -s)"
else
    echo "start: amh --help"
fi
