# Bugs: switching threads, "switch next"
(authored by agents unless marked 🧑)

above: [all bugs](../BUGS.md)

## "New chat" did not open the new chat (Neovim)
- cause: the answer "Chat opened. [switch: ...]" arrived just as the command session closed and autoplay began to read it. The core's `Play` after the session then took it for a reading loaded before the session: it stopped it and loaded it again. The stop dropped what waited for the end of the reading, here the switch
- fix (amh.nvim `handsfree.lua`, `player.lua`, `conversation.lua`): only a reading that was loaded at the session's start is dropped; what waits for the end of a reading also survives a new reading of the same thread; "Chat opened." and "Agent started." switch at once, as in the web app
- kept fixed by: shared scenarios `new_chat_opens_after_the_command`, `switch_after_the_answer_to_a_command_is_read`

## Neovim: a switch waited for the disk before its first sound (CI, found by an agent)
- cause: each switch writes the thread shown to `zulip_last_thread.json`, and Vim's `writefile` waits for the disk (`fsync`). Usually 1 ms; delaying only that call by 300 ms makes `switch_speed` fail in the way seen once in CI (about 0.3 s). That a slow disk was the cause in that run is likely, not proven
- fix: that write no longer waits (`"S"`)
- kept fixed by: Neovim `tests/switch_speed.lua`, where every write that waits for the disk takes 300 ms

## Silence after a switch with autoplay off
- symptom: a switch in the web app gave only silence: no waiting sound, no word that there was nothing to play
- cause (phone log): autoplay was off and the thread had 4 unread messages. Autoplay had been turned off within the 2 minutes before; by what is not in the log, perhaps an accidental tap on Auto. A switch with autoplay off said nothing after "Now on X"
- fix, both apps: the core's `after_switch` answers `Held` or `NothingHeld`: "There are new messages, but autoplay is off." or "There is nothing new to play here."; still nothing is read. A change of autoplay is logged (web: with button, settings or key), and in voice control said
- also: the spoken commands "autoplay on", "autoplay off", "autoplay" (`grammar.rs` `Cmd::Autoplay`; shared scenarios `autoplay_on_by_voice`, `autoplay_off_by_voice`), asked for by the human; the sentence after a switch comes only in voice control
- kept fixed by: shared scenarios `switch_with_autoplay_off_reads_nothing`, `switch_with_autoplay_off_and_nothing_new`

## A footer-only message keeps its thread first for "switch next"
- symptom: the web app switched to a thread whose last message only changed pending items, played nothing and no end sound, and "switch next" kept coming back to it
- cause: an amh message that is only a footer ("pending item created:" / "open items:" with bullets) has no speech chunks. On a voice switch the web told the core the thread had nothing to read (`ThreadChanged.playable` was "some unread message has chunks", nvim sends "any unread"), so after "Now on X" the core never asked for autoplay. The web's own autoplay try ran while the human was still speaking the command (`autoplay_gate`: speaking -> No, no retry) and nothing asked again. So `plan::autoplay`'s `mark_heard` for the chunkless message never ran: it stayed unread, the thread stayed first in `rank_threads`, and no end sound came
- fix: the web sends `playable` = any unread message from others (as nvim); the core then asks for reading after the announce; autoplay marks the chunkless message read (`Heard`) and, nothing to play, the web gives the end-of-messages beep (`QueueEnd`) instead of "nothing new"
- kept fixed by: web scenario `footerOnlyMessageIsReadOnSwitch` (fails before the fix: no end beep, message unread, "switch next" returns to the thread); core `switch_to_unread_with_nothing_to_say_still_asks_for_autoplay`, `autoplay_marks_an_unread_message_with_nothing_to_say_read`
- deployment: pending web deploy (no core ABI change)

## Web switching plays a reading with autoplay off
- symptom: a switch in the web app played part of a message although autoplay was off
- cause: the web pushed `autoplay=1` to the core whatever the setting, so with voice control on and autoplay off the core's settle after a switch asked `Play` and the page resumed the reading cut off there
- fix: the web pushes its real autoplay setting to the core
- kept fixed by: web scenario `switchAutoplayOffPlaysNothing`, unit "core owns loading, connection and end sounds" (autoplay=0 switch plays nothing); core `a_switch_with_nothing_to_read_has_no_loading_sound_and_no_play`
- deployment: pending web deploy

## "Switch next" went to the newest thread instead of the top of the list
- symptom: "switch next" did not go to the highest thread of the list
- cause: task priorities had become negative; `Topic.prio` was unsigned, so the core read each as none and ordered threads by newest message. Web only, by voice: the list on screen and the "next" button are sorted by the page and were right. Neovim gives its rows' order as the newest ids, which hid it
- fix: `Topic.prio` is signed (`grammar.rs`), also when saved for a live swap (`voice.rs`)
- kept fixed by: `tests/voice_sim.rs` `switch_next_goes_to_the_top_priority_below_zero`; shared scenario `switch_next_goes_to_the_top_priority`

## Silence after a switch, then every sound at once at the unlock
- symptom: on a phone whose screen had been locked, nothing played after "switch next", then every sound at once at the unlock
- cause of the silence (log): a pause (tap, lock screen or headphones) set the hold of `tap.rs`; a switch cleared the core's `user_held` but not that hold, so the page refused each Play. Fix: `switchTopic` clears it
- cause of the sounds at once: not in the log. Found by reading: a prompt or tone that overran its time was given up on but its element never stopped, so one the phone froze while locked could sound at the unlock. Fix: `player.mjs` stops it, and logs "not over after". Not tried on a phone
- kept fixed by: shared scenario `a_pause_ends_with_the_switch`; web scenario `frozenSoundsStayOffAfterTheUnlock`
