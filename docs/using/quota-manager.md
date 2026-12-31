# Track Claude and Codex quota
(authored by agents)

What you get

- `amh quota status`: what is left of each account, and when it resets
- the account that resets soonest is used first
- when quota would run out before its reset, the least important agents wait,
    and go on by themselves

What you need

- [CLIProxyAPI](https://github.com/router-for-me/CLIProxyAPI),
    a local program that sends the requests of Claude Code and Codex through
    accounts you logged in to it
    - amh reads its management interface, so set a management key there
    - we use a build of our own; amh was not tried with a released one
    - check yourself whether your provider's terms allow such a proxy
- Claude Code and Codex set up to use that proxy, with one of the `api-keys`
    of the proxy's own `config.yaml` as KEY and its port, here 8317
    - Claude Code, in `~/.claude/settings.json`:
        ```json
        {"env": {"ANTHROPIC_BASE_URL": "http://127.0.0.1:8317", "ANTHROPIC_AUTH_TOKEN": "KEY"}}
        ```
    - Codex, in `~/.codex/config.toml`, with KEY in
        the environment variable `PROXY_KEY`:
        ```toml
        model_provider = "proxy"   # above every [section]

        [model_providers.proxy]
        name = "proxy"
        base_url = "http://127.0.0.1:8317/v1"
        env_key = "PROXY_KEY"
        wire_api = "responses"
        ```

Steps

1. Put the management key into a file only you can read.
1. Name it in `env.toml`:
    ```toml
    [quota]
    proxy_url = "http://127.0.0.1:8317"   # where your proxy listens; amh's own default is port 18318
    proxy_key_file = "/home/you/.config/proxy-management-key"
    ```
1. Try the observer; without `--live` it changes nothing and
    prints what it would do: `amh quota serve`; end it with Ctrl-C
1. Keep it running with `--live`; on Linux,
    copy [amh-quota.service](../../amh-quota.service) to
    `~/.config/systemd/user/`, put your path of `amh` into it, then
    `systemctl --user enable --now amh-quota`.

Check: `amh quota status` lists your accounts after at most 5 minutes.
"unknown" means that the observer cannot read the proxy.

Choices, under `[quota]`

- `priority_pause = "false"`: never let agents wait
- `deny = "a.json, b.json"`: accounts (names of the proxy's files) never to
    use
- `redeem = "true"`: use reset credits of an account when
    it reaches its limit
- `usage_db`: a database of all requests, for a better forecast;
    the program that fills ours is not public, and without it amh goes by
    the percentages the accounts report

Who waits first: `amh task priorities` shows the order, `amh task priority`
changes it.
Managers never wait, nor do the tasks in `[hold]` `never = "a.md, b.md"`.
Your own messages always get through.

[How it works](../internals/quota-manager.md)
