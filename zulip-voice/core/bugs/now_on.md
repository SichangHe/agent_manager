# Bugs: "Now on X" and other announcements of a switch
(authored by agents unless marked 🧑)

above: [all bugs](../BUGS.md)

"Now on X" below is the announcement of a switch. It says only the name of X since the words before it delayed the reading; the relay makes the same text ahead (`prerenderAnnounces`), so relay and web change together.

## "Now on X" came only after the thread had loaded
- symptom: the announcement must come as soon as a thread opens, with the waiting sound while it loads; it came only after the first message had loaded
- cause, both apps: an announcement still running 1.5 s after it began, while the reading loaded, was stopped for the waiting sound and said after loading. That also cut one already being spoken
- cause, Neovim: a switch by hand was announced when the history had come, and not at all when there was something to read
- fix: the shell tells the core when the speech is made (tag 36 `AnnounceReady`): speech that is there is never cut; one stopped while it was made is said as soon as it is there, and the waiting sound goes on after it. Neovim announces at the open. In voice control the waiting sound also plays while a thread's history is fetched for the first time
- not changed: speech not made ahead still takes its time to make (about 1 s on the phone)
- kept fixed by: core `slow_announce_is_said_before_loading_ends`, web scenario `switchSaysWhereBeforeItLoads`, nvim e2e `switch_says_where_before_it_loads`

## web: a switch by hand said no "Now on X"
- symptom: a regression: the web app no longer named the agent aloud on a switch
- cause: 32317e0 moved "Now on X" into the core: `on_thread` announces only a voice switch, and a switch by hand only when the shell sends `Announce` (tag 22, added for nvim in e10c92a). The web's `announceSwitch` sent only the thread change, so every tap, key, search, next/previous button or urgent pop-up switch was silent (before 32317e0 the web said "Now on X" for any switch with voice control on). Voice switches still announced (unchanged by this fix; web scenario `voiceSwitchSaysNowOn`)
- fix: web `announceSwitch` sends `Announce` after the change for every switch; the core says an announce once (`Ev::Announce` of a thread whose announce is playing or queued is the same one, so a voice switch is not said twice) and not with voice control off; a stopped announce no longer counts as playing
- kept fixed by: web scenario `handSwitchSaysNowOn` (fails before the fix), core `announce_told_for_every_switch_is_said_once`
- deployment: pending web deploy (core and shell in one build; no ABI change)

## "Now on X" lost when the change to X reached the core after it (found by the simulation)
- symptom: as the entry below, for any shell that sends the announce of a switch by hand before the thread change (nvim fixed its order; the core still dropped it)
- cause: `on_thread` cut every sound, also the announce of the thread being changed to
- fix: the change to X keeps an announce of X that is playing or waiting; it is said after the change
- kept fixed by: core `fuzz_hand_switch_announce_in_either_order` (fails before the fix, seed 1)
- deployment: pending voice-core release (no ABI change)

## nvim: opening a thread while a sound played could lose "Now on X" (found by an agent)
- symptom: nvim e2e `urgent_thread_opens_the_agent_thread` (unmasked once the e2e lid was open): "Now on beta" never said, "There is nothing new to play here." instead; 3 of 4 runs on a Mac
- cause: nvim told the core of one switch in two messages from two places: the announce from the load (`decide_playback` -> `handsfree.announce`) and the thread change from a 100 ms poll (`watch`). When the poll came second, the core's thread change interrupted every sound and dropped the queued announce (and the voice-on start tone)
- fix: `handsfree.announce` tells the core the thread change first (`sync_thread`), so the order is always thread change, then announce
- kept fixed by: nvim e2e `urgent_thread_opens_the_agent_thread` (8/8 after; 1 of 4 before)
- deployment: pending plugin update (no core change)

## Urgent thread announced twice in nvim
- symptom: (found by the step 5 e2e, no human report) opening an urgent-channel thread in nvim said "Now on urgent · beta", "There is nothing new to play here", then "Now on beta" and "nothing new" again
- cause: the core's `redirect_of` matched only the web's thread names (`beta`); nvim lists `AMH > beta`, so the core never knew where an urgent thread leads, while nvim redirected with its own lookup
- fix: `redirect_of` matches `AMH > topic` case aside; nvim asks the core (`handsfree.redirect`) (DESIGN "Step 5 done")
- kept fixed by: nvim e2e `urgent_thread_opens_the_agent_thread`, core `an_urgent_thread_redirects_to_its_thread_in_either_naming`
- deployment: pending voice-core release (ABI 6) and plugin
