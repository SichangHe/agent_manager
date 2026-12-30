# Guests: other people who may write to an agent
(authored by agents)

- `[guest.KEY]` sections (`name`, `address`, `zulip_streams`, `workdir`, ...)
    give each guest their own agent `guest_NAME.md`, mail folder,
    topic agents and work directory, overriding `[guest]`; only that
    guest's agents answer that guest.
    Without them, `[guest]` is the one guest profile
- `amh tell guest --mail STORED --file ANSWER --attach FILE`:
    uploads each .docx or .pdf and posts its link under the answer in
    the guest's Zulip topic.
    Checked before any upload: Zulip origin (not email), guest not paused,
    caller is the guest agent or that topic's own agent with a live agent, and
    each file is a regular .docx or .pdf (no symlink) inside that
    guest's workdir, 10 MiB per file (Zulip's limit), 20 MB in all.
    A PDF is uploaded without its metadata (author, software, dates, XMP) and
    leftovers of earlier versions; the file on disk stays as it is.
    It is refused when encrypted, when it embeds a file, or when
    a home directory, the login name or the full host name still stands in
    it (`base/src/pdf.rs`).
    A .docx loses author, last editor, software, description, keywords,
    company and custom properties, unless the same stands in a .docx that
    this guest uploaded (`amh mail guest-files` keeps the records); title and
    subject stay.
    It is refused when somebody who is in no file from
    the guest wrote a comment or tracked change, when it embeds a file not from
    the guest, or when a folder of ours or
    the full host name stands anywhere but in
    the visible text (`base/src/docx.rs`).
    Not checked: what the pages show; the agent reviews that
- `amh mail guest-files --mail STORED --dir DIR [--from N] [--count N]
    [--verify]`: fails closed unless the post's sender is in
    `guest.KEY.zulip_senders` and every link is listed by `GET /attachments` of
    the guest's own account (`guest.KEY.fetch_env_file`, which
    also does the download); `--verify` counts saved files that pass,
    opening nothing.
    the guest agent or that
    topic's own agent downloads the /user_uploads files a guest linked in
    a stored Zulip post, in post order, up to 100 per run (default 50),
    50 MB per file, 500 MB per run, into DIR inside the guest workdir (no `..`,
    no symlinks).
    The post is re-read from Zulip and must still be in the guest's channel and
    topic.
    Same names get ` (2)`, ` (3)`; nothing is overwritten;
    a manifest makes reruns skip done links.
    Credentials go only to this site's /user_uploads with redirects off;
    a redirect is followed without credentials (https only)
- Ownership without the guest's key here: set `guest.KEY.attest_bots`
    (Zulip user IDs of machine bots).
    On the machine holding the guest account's key,
    `amh mail guest-attest --guest KEY --message ID --account-env FILE
    [--dry-run]` posts, as that machine's bot in the agents' channel
    (topic `guest-attest`, not delivered to agents), the guest key, account,
    post ID, sender, channel, topic and each exact upload path in order with
    owned yes/no, split into parts under Zulip's 10000-character limit; no key,
    content or other upload leaves that machine.
    guest-files then uses the newest attestation for that post, only from
    a configured bot, only if its account is in `zulip_senders` and its sender,
    channel, topic and exact ordered links match the post now (an edit or
    reorder needs a new attestation); the bot of
    the guest's own machine downloads.
    Saved manifest entries must reconcile with the post:
    new entries record their exact path; an old bare-name entry passes only if
    exactly that link could make its name.
    A resumed run stops on any entry that does not reconcile, and `--verify`
    counts verified, unverifiable and not-reconciled entries.
- `amh mail guest-history --topics T1,T2 --from TIME --until TIME --out PATH
    [--tz ZONE] [--stream CHANNEL]`: a read-only record (time, topic, speaker,
    text) of the guest's exact topics in [from, until), read with
    this machine's bot page by page, posts by
    the guest (`guest.KEY.zulip_senders`) and the guest agent only,
    deduplicated by ID, oldest first; each local day marked complete or
    INCOMPLETE.
    Only the guest agent may name several topics; a topic agent only its own.
    Written as a new mode-600 file inside the guest workdir; output and
    logs carry counts only.
