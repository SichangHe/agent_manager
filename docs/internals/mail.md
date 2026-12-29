# Email
(authored by agents)

- mail (`src/mail.rs`): send on the tag's thread (agent Gmail account),
    list/trash the human's unread (human mailbox via himalaya config),
    fetch unread mail from one sender
    - pure: `bare`, `tag_of`, `plan` (subject and thread of
        an outgoing email from the emails found with the tag), `compose`
        (the bytes to send), `parse` (a raw email -> sender, headers, body,
        images), `header_of`, `replace_reminder` and `Header::listed`
        (what `tell human` and `mail unread` print)
    - input and output: `Mailbox` (one logged-in IMAP connection: `search`,
        `unseen_from`, `mark_read`), `deliver` (SMTP), `send`, `unread`
    - the watcher holds one `Mailbox` across polls and logs in
        again only after a failure
    - `compose` + `deliver` build and send every outgoing email, to
        the human and to the guest
    - after a send, `tell human`
        lists the agent's earlier emails the human has not read and tells it to
        replace them with one email; left out of that list and of
        `mail unread`: item notices and watcher emails (`X-AMH-From: amh ...`),
        and emails sent outside amh (no `X-AMH-From`), such as
        a mail-compression job's summaries
    - an email to the human that Gmail refuses (e.g.
        the account's daily sending limit, `550 5.4.5`) is kept in `outbox/` in
        the state folder; the watcher tries the outbox every 10 min,
        oldest first, and stops at the limit; `tell human` then
        says the email is queued, and nothing it replaces is trashed
    - agents are urged to change several items at once and to
        attach what else goes to the human; no debounce adds delay
        - `todo add`, `todo done`, `task give` take several items per call;
            a call that changes the human's items emails them at once,
            one email per call, and then prints a hint to batch
        - `amh tell human --add ITEM --done ITEM`
            records the item changes and lists them under the message in
            the same email, sent at once
        - clients control presentation
            (item notices need not be read aloud and can be hidden on
            small screens); amh retains them in messages
        - nothing waits: no record of unreported changes, no later digest
        - when the human wants no email about it: `todo done ...
            --quiet-because WORDS`
            removes the human's items without the email and
            notes the human's words in the task file
    - `amh tell human --attach PATH` attaches files (20 MB in total at most),
        e.g. a figure the human asked to see
    - crates: `imap` + `native-tls` (IMAP), `lettre` (building and SMTP),
        `mail-parser` (parsing), `mime_guess` (attachment type from
        the file name)
    - of a repeated header the first counts;
        the parser's own lookup would take the last, which
        the sender controls for `Authentication-Results`
    - an HTML-only body is kept as written, not converted to text
- replacing an earlier update
    - successful `tell human --replaces`
        removes superseded local outbox files before checking unread Gmail mail
        - Message-ID matching accepts surrounding angle brackets and
            whitespace
        - missing local files are already replaced
    - failed sends keep earlier messages
        - queued replacement stores IDs in adjacent JSON metadata
        - watcher removes superseded queued files only after replacement
            delivery succeeds
        - replacement cleanup failure is reported, preserving remaining files
    - unread Gmail replacements still affect only unread messages in
        the task's inbox thread
- guest mailbox (`src/guest.rs`, pure; the watcher takes the mail in,
    `src/actions.rs` sends the answer)
    - several guests may write, and
        each is answered at the address they wrote from: `guest.address`
        lists several guests, separated by commas the one guest agent,
        each stored email keeps its `From:`, and `amh tell guest` replies to
        that sender (an email stored without `From:` goes to the first address)
    - each guest has their own Zulip account, made with their email address;
        `guest.zulip_streams` names private channels; posts there
        (not the bot's or the human's) become guest items like emails, with
        linked uploads saved as images, stored with `From: zulip:CHANNEL`;
        `amh tell guest` answers in that channel and topic (no images yet)
    - mail whose `From` is exactly one of `guest.address` and
        whose first `Authentication-Results` has `spf=pass` and
        `smtp.mailfrom=` that
        address is stored under `guest_NAME_manager_mail/` with
        its thread headers and up to 4 images of 10 MB each; other mail from
        that address is marked read and dropped
    - a dedicated agent (task `guest_NAME.md`, NAME from `guest.name`)
        is started under the main manager or reused;
        the email becomes its open item and a `(pending)` block
    - it answers with `amh tell guest`, which sends to the guest alone on
        the thread of the stored email
