# Apple Mail probe: reading the work account

The work Microsoft 365 account can't be forwarded or read through the
Graph API: the tenant blocks both (tested 2026-11-13). It syncs in Apple
Mail on the Mac, so the Atrium app reads Mail's local store instead
([email](components/email.md)). This page records what the store looks
like and which approach the watcher takes. Probed on 2026-11-14, macOS
27.2, Mail store `V10`.

## Run the probe

The probe prints metadata only (dates, senders, subjects, file paths),
never a body, and opens everything read-only. The terminal (or T3 Code)
needs **Full Disk Access**.

```sh
cargo run -p atrium-edge-client --example applemail -- schema
cargo run -p atrium-edge-client --example applemail -- accounts
cargo run -p atrium-edge-client --example applemail -- recent <account> [n]
cargo run -p atrium-edge-client --example applemail -- watch <account>
```

## Where things are

```mermaid
flowchart LR
  subgraph lib["~/Library/Mail/V10"]
    idx[("MailData/Envelope Index<br/>SQLite, WAL")]
    acct["&lt;account UUID&gt;/<br/>Inbox.mbox/&lt;UUID&gt;/Data/…/Messages/<br/>&lt;ROWID&gt;.emlx"]
  end
  accts[("~/Library/Accounts/Accounts4.sqlite")]
  idx -- "messages.ROWID = file name" --> acct
  accts -- "ZACCOUNT.ZIDENTIFIER = account UUID<br/>description, user name" --> idx
```

- **The index** is `~/Library/Mail/V<n>/MailData/Envelope Index`, SQLite
  in WAL mode. `V10` is current; the watcher takes the highest `V<n>`.
- **Accounts** are the UUID in each mailbox's URL: `mailboxes.url` is
  `ews://<account UUID>/Inbox` for the Exchange account (M365 through EWS),
  `local://<UUID>/…` for On My Mac. The same UUID is a folder next to
  `MailData`, and `ZACCOUNT.ZIDENTIFIER` in
  `~/Library/Accounts/Accounts4.sqlite`, whose `ZACCOUNTDESCRIPTION`
  ("Exchange") and `ZUSERNAME` (the address) name it for the Settings
  picker.
- **Messages** are rows in `messages`, joined by id to the deduplicated
  strings: `sender` → `addresses` (`address`, `comment` = display name),
  `subject` → `subjects`, `summary` → `summaries`, `mailbox` →
  `mailboxes`. Recipients are `recipients` (`message`, `address`, `type`
  0 = To, 1 = Cc, `position`). `date_received` and `date_sent` are Unix
  seconds. `conversation_id` threads them; `message_global_data`
  (`messages.global_message_id`) has the `Message-ID` header
  (`message_id_header`).
- **Bodies** are `.emlx` files under the account folder, named by the
  message's `ROWID`: a line with the byte count, the raw RFC 822 message,
  then a property list (`date-received`, `flags`, `remote-id`,
  `conversation-id`). `<ROWID>.partial.emlx` is a message whose
  attachments weren't downloaded; its text is there. Every one of the
  1,160 work messages had a file: Mail downloads bodies for Exchange.
- **Apple's own categories** are in `message_global_data`:
  `model_category` (0 Primary, 1 Transactions, 2 Updates, 3 Promotions),
  `model_subcategory`, `model_high_impact` and `urgent`; `messages` adds
  `automated_conversation` (seen: 0 for most Primary mail, 2 for most
  Updates and Promotions), `unsubscribe_type` and `list_id_hash`. In the
  work inbox about half is Primary; the rest is Updates and Promotions.

## How new mail shows up

- `messages.ROWID` grows as Mail **stores** rows, not by date: a resync
  gives old mail new, higher ids (the highest ids were 2025 mail). So the
  cursor is the highest `ROWID` handled, filtered to the account's Inbox,
  and the first run takes mail received in the last few days instead.
- A moved message gets a new row (and `ROWID`). Moving one back into the
  Inbox would look new, so each message is keyed by its `Message-ID`
  header (`applemail:<account>:<Message-ID>`), and the hub's idempotency
  keys drop repeats.
- Polling is enough: one indexed query on `messages` per minute is cheap,
  and file events on the WAL would fire on every flag change. Mail only
  updates the store while it runs, so mail that arrived while Mail was
  closed comes in when Mail next syncs, then within a minute.
- Reading: the index is opened read-only (`SQLITE_OPEN_READ_ONLY`) while
  Mail writes it. WAL lets readers in; a read that hits a lock waits up to
  2 s and is tried at the next poll. Nothing ever writes to Mail's files.

## Permission

Reading `~/Library/Mail` needs **Full Disk Access** for the Atrium app
(System Settings → Privacy & Security → Full Disk Access). Without it,
`read_dir` answers "Operation not permitted". There is no prompt for it:
Settings explains it, and a button opens
`x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles`.
A rebuilt, unsigned app may lose the grant, like Accessibility.

## The approach

The watcher in the Atrium app ([work mail](components/edge.md#work-mail-from-apple-mail))
polls the index every minute for new rows
in the chosen account's Inbox, reads each body from its `.emlx`, skips
what Apple and the headers already mark as bulk, and classifies the rest
on the Mac. Only the resulting items (and, for skipped mail, sender,
subject and date) go to the hub ([email](components/email.md)).
