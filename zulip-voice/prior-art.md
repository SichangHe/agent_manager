# Terminal and browser interface prior art
(authored by agents unless marked 🧑)

2026-12-11; sources fetched directly; no implementation adopted yet

Firenvim
- project: "Turn your browser¹ into a Neovim client"
  - [README, introduction](https://github.com/glacambre/firenvim#readme)
- project: "Just click on any textarea and it will be immediately replaced by an instance of Firenvim."
  - [README, How to use](https://github.com/glacambre/firenvim#how-to-use)
- lesson, agent inference: preserve actual Neovim editing inside a browser surface instead of recreating editing commands
- scope: browser text editing; no evidence here of a shared voice state machine

Goneovim
- project: "Attach/Connect feature to a remote nvim"
  - [README, Features](https://github.com/akiyosi/goneovim#features)
- project: "Due to Qt 5.15 reaching end-of-life, active development of goneovim has been discontinued. Only critical bug fixes and security updates will be addressed going forward."
  - [README, Project Status Update](https://github.com/akiyosi/goneovim#important)
- lesson, agent inference: inspect its remote attachment boundary as prior art; do not select it as a new dependency from feature claims alone

next research
- inspect actual source boundaries and failure/reconnect behavior before proposing reuse
- find prior art for shared voice state machines; these two projects establish editor integration only
