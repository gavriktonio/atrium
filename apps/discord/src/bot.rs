//! The Discord side: which messages the bot answers, conversations in
//! threads, DM approval by the owner, delete confirmations and replies.
//!
//! - In the configured servers it answers a message that mentions it or
//!   replies to it, in any channel, in a new thread from that message (or
//!   in the thread it was asked in). Then it answers every message in that
//!   thread, except those addressed only to someone else.
//! - A DM from the owner, or from someone the owner approved, is a
//!   conversation of its own. Someone new is asked to wait, and the owner
//!   gets a DM with Approve and Deny buttons.
//! - A delete the agent asks for is shown with Confirm and Cancel buttons;
//!   only the person who asked (or the owner) can confirm it.
//! - It leaves any other server it is added to.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serenity::all::{
    AutoArchiveDuration, ButtonStyle, Channel, ChannelId, ChannelType, ComponentInteraction,
    Context, CreateActionRow, CreateAllowedMentions, CreateButton, CreateInteractionResponse,
    CreateInteractionResponseMessage, CreateMessage, CreateThread, EditMessage, EventHandler,
    GatewayIntents, Guild, GuildId, Interaction, Message, Ready, UserId,
};
use tokio::sync::Semaphore;

use crate::agent::{self, Run};
use crate::codex::Codex;
use crate::config::{Access, Config};
use crate::prompt::{self, Speaker};
use crate::store::{DmAccess, RunEnd, Store};
use crate::text;
use crate::tool::{self, Verdict};

const APPROVE: &str = "dm-approve:";
const DENY: &str = "dm-deny:";
const CONFIRM_DELETE: &str = "delete-ok:";
const CANCEL_DELETE: &str = "delete-no:";

/// The gateway events the bot needs. Message Content is privileged: switch
/// it on in the developer portal (Bot → Privileged Gateway Intents).
pub fn intents() -> GatewayIntents {
    GatewayIntents::GUILDS
        | GatewayIntents::GUILD_MESSAGES
        | GatewayIntents::DIRECT_MESSAGES
        | GatewayIntents::MESSAGE_CONTENT
}

/// What to do with a DM.
#[derive(Debug, PartialEq, Eq)]
pub enum DmRoute {
    Run,
    /// Not approved yet: make sure the owner was asked, tell the sender.
    Wait,
    Ignore,
}

pub fn dm_route(is_owner: bool, access: DmAccess) -> DmRoute {
    if is_owner {
        return DmRoute::Run;
    }
    match access {
        DmAccess::Approved => DmRoute::Run,
        DmAccess::Unknown | DmAccess::Pending => DmRoute::Wait,
        DmAccess::Denied => DmRoute::Ignore,
    }
}

/// Whether a message is for the bot: it mentions the bot, or replies to
/// one of its messages. In a followed thread, also any message that is not
/// addressed only to someone else.
pub fn addressed(mentions: &[u64], replies_to: Option<u64>, bot_id: u64, followed: bool) -> bool {
    let to_bot = mentions.contains(&bot_id) || replies_to == Some(bot_id);
    let to_others =
        mentions.iter().any(|m| *m != bot_id) || replies_to.is_some_and(|r| r != bot_id);
    to_bot || (followed && !to_others)
}

/// What the person reads when an answer failed. The details go to the log.
pub fn failure_message(failure: &str, calls_ran: usize) -> String {
    let f = failure.to_lowercase();
    let what = if f.contains("usage limit") || f.contains("rate limit") || f.contains("429") {
        "I've hit my usage limit for now. Try again later."
    } else if f.contains("not logged in") || f.contains("401") || f.contains("unauthorized") {
        "My AI sign-in has expired; the owner needs to sign Codex in again."
    } else if f.contains("no answer within") || f.contains("steps") {
        "That took too long. Try a narrower question."
    } else if f.contains("must not have") {
        "I stopped: the agent tried to use something it isn't allowed to."
    } else {
        "Sorry, something went wrong. The owner can find the details in the bot's log."
    };
    if calls_ran > 0 {
        format!("{what} ({calls_ran} Atrium calls ran before that; check what changed.)")
    } else {
        what.to_owned()
    }
}

pub struct Handler {
    config: Config,
    codex: Codex,
    store: Store,
    /// The developer instructions with the work token, and with the
    /// owner's in the owner's DM.
    instructions: String,
    owner_instructions: String,
    runs: Semaphore,
    /// One turn at a time per conversation, in the order they got the lock.
    locks: Mutex<HashMap<u64, Arc<tokio::sync::Mutex<()>>>>,
    bot_id: AtomicU64,
}

impl Handler {
    pub fn new(config: Config, store: Store) -> Self {
        let runs = Semaphore::new(config.agent.max_concurrent);
        Self {
            codex: Codex::new(config.clone()),
            config,
            store,
            instructions: prompt::instructions(Access::Work),
            owner_instructions: prompt::instructions(Access::Owner),
            runs,
            locks: Mutex::default(),
            bot_id: AtomicU64::new(0),
        }
    }

    fn allowed(&self, guild: GuildId) -> bool {
        self.config.discord.guilds.contains(&guild.get())
    }

    fn is_owner(&self, user: UserId) -> bool {
        user.get() == self.config.discord.owner
    }

    fn lock(&self, channel: u64) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        locks.entry(channel).or_default().clone()
    }

    async fn leave_if_foreign(&self, ctx: &Context, guild: GuildId) {
        if !self.allowed(guild) {
            tracing::warn!(guild = guild.get(), "not a configured server: leaving");
            if let Err(e) = guild.leave(&ctx.http).await {
                tracing::error!(guild = guild.get(), error = %e, "could not leave");
            }
        }
    }

    /// A message in a server: the channel to answer in, if any.
    async fn guild_target(&self, ctx: &Context, msg: &Message, bot_id: u64) -> Option<ChannelId> {
        let channel = msg.channel_id;
        let followed = self.store.conversation(channel.get()).ok()?.is_some();
        let mentions: Vec<u64> = msg.mentions.iter().map(|u| u.id.get()).collect();
        let replies_to = msg.referenced_message.as_ref().map(|r| r.author.id.get());
        if !addressed(&mentions, replies_to, bot_id, followed) {
            return None;
        }
        if followed {
            return Some(channel);
        }
        let is_thread = matches!(
            channel.to_channel(&ctx.http).await,
            Ok(Channel::Guild(c)) if matches!(
                c.kind,
                ChannelType::PublicThread | ChannelType::PrivateThread | ChannelType::NewsThread
            )
        );
        let target = if is_thread {
            channel
        } else {
            let clean = text::clean(&msg.content, bot_id, &mention_names(msg));
            let thread = CreateThread::new(text::thread_name(&clean))
                .auto_archive_duration(AutoArchiveDuration::OneDay);
            match channel
                .create_thread_from_message(&ctx.http, msg.id, thread)
                .await
            {
                Ok(t) => t.id,
                Err(e) => {
                    // A forum, voice chat or missing permission: answer
                    // here once, without a conversation to follow.
                    tracing::warn!(channel = channel.get(), error = %e, "no thread");
                    return Some(channel);
                }
            }
        };
        if let Err(e) = self
            .store
            .start_conversation(target.get(), msg.author.id.get())
        {
            tracing::error!(error = %e, "could not save the conversation");
        }
        Some(target)
    }

    async fn on_dm(&self, ctx: &Context, msg: &Message) -> Option<ChannelId> {
        let user = msg.author.id.get();
        let access = match self.store.dm_access(user) {
            Ok(a) => a,
            Err(e) => {
                tracing::error!(error = %e, "dm access");
                return None;
            }
        };
        match dm_route(self.is_owner(msg.author.id), access) {
            DmRoute::Run => {
                let _ = self.store.start_conversation(msg.channel_id.get(), user);
                Some(msg.channel_id)
            }
            DmRoute::Wait => {
                // Asks the owner until the request reaches them.
                if self
                    .store
                    .request_dm(user, &msg.author.name)
                    .unwrap_or(false)
                    && self.ask_owner(ctx, msg).await
                {
                    let _ = self.store.owner_asked(user);
                }
                say(
                    ctx,
                    msg.channel_id,
                    Some(msg),
                    "The owner hasn't approved direct messages for you yet; if they do, I'll \
                     tell you here. Until then, mention me in the team's server.",
                )
                .await;
                None
            }
            DmRoute::Ignore => None,
        }
    }

    /// DMs the owner the request with Approve and Deny buttons. True when
    /// it was delivered.
    async fn ask_owner(&self, ctx: &Context, msg: &Message) -> bool {
        let owner = UserId::new(self.config.discord.owner);
        let who = &msg.author;
        let content = format!(
            "**{}** (@{}, id {}) wants to message Atrium directly. Approve?",
            display_name(msg),
            who.name,
            who.id
        );
        let buttons = CreateActionRow::Buttons(vec![
            CreateButton::new(format!("{APPROVE}{}", who.id))
                .label("Approve")
                .style(ButtonStyle::Success),
            CreateButton::new(format!("{DENY}{}", who.id))
                .label("Deny")
                .style(ButtonStyle::Danger),
        ]);
        let sent = match owner.create_dm_channel(&ctx.http).await {
            Ok(dm) => {
                dm.id
                    .send_message(
                        &ctx.http,
                        CreateMessage::new()
                            .content(content)
                            .components(vec![buttons])
                            .allowed_mentions(CreateAllowedMentions::new()),
                    )
                    .await
            }
            Err(e) => Err(e),
        };
        match sent {
            Ok(_) => true,
            Err(e) => {
                tracing::error!(error = %e, "could not ask the owner; asking again on the next DM");
                false
            }
        }
    }

    async fn on_button(&self, ctx: &Context, c: &ComponentInteraction) {
        let id = c.data.custom_id.as_str();
        if let Some(u) = id.strip_prefix(APPROVE) {
            self.on_dm_decision(ctx, c, u, true).await;
        } else if let Some(u) = id.strip_prefix(DENY) {
            self.on_dm_decision(ctx, c, u, false).await;
        } else if let Some(d) = id.strip_prefix(CONFIRM_DELETE) {
            self.on_delete(ctx, c, d, true).await;
        } else if let Some(d) = id.strip_prefix(CANCEL_DELETE) {
            self.on_delete(ctx, c, d, false).await;
        }
    }

    async fn on_dm_decision(
        &self,
        ctx: &Context,
        c: &ComponentInteraction,
        user: &str,
        approve: bool,
    ) {
        let Ok(user) = user.parse::<u64>() else {
            return;
        };
        if !self.is_owner(c.user.id) {
            ephemeral(ctx, c, "Only the owner decides who may DM Atrium.").await;
            return;
        }
        if let Err(e) = self.store.decide_dm(user, None, approve) {
            tracing::error!(error = %e, "could not save the decision");
            return;
        }
        let done = format!(
            "{} {}",
            c.message.content,
            if approve {
                "**Approved.**"
            } else {
                "**Denied.**"
            }
        );
        let update = CreateInteractionResponseMessage::new()
            .content(done)
            .components(vec![]);
        let _ = c
            .create_response(&ctx.http, CreateInteractionResponse::UpdateMessage(update))
            .await;
        if approve && let Ok(dm) = UserId::new(user).create_dm_channel(&ctx.http).await {
            say(
                ctx,
                dm.id,
                None,
                "You can message me here now. Ask me about the team's tasks and meetings.",
            )
            .await;
        }
        tracing::info!(user, approve, "dm decision");
    }

    async fn on_delete(&self, ctx: &Context, c: &ComponentInteraction, id: &str, confirm: bool) {
        let Ok(id) = id.parse::<i64>() else {
            return;
        };
        let pending = match self.store.waiting_delete(id) {
            Ok(Some(d)) => d,
            Ok(None) => {
                ephemeral(ctx, c, "That was already decided.").await;
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "delete lookup");
                return;
            }
        };
        if c.user.id.get() != pending.requester && !self.is_owner(c.user.id) {
            ephemeral(ctx, c, "Only the person who asked for this can confirm it.").await;
            return;
        }
        let who = c.user.name.clone();
        let call = tool::display(&pending.args);
        if !confirm {
            if self
                .store
                .claim_delete(id, "cancelled", c.user.id.get())
                .unwrap_or(false)
            {
                let update = CreateInteractionResponseMessage::new()
                    .content(format!("~~`{call}`~~ Cancelled by {who}."))
                    .components(vec![]);
                let _ = c
                    .create_response(&ctx.http, CreateInteractionResponse::UpdateMessage(update))
                    .await;
            }
            return;
        }
        if tool::check(&pending.args) != Verdict::Confirm
            || !self
                .store
                .claim_delete(id, "running", c.user.id.get())
                .unwrap_or(false)
        {
            ephemeral(ctx, c, "That was already decided.").await;
            return;
        }
        // The CLI can take longer than Discord's three seconds.
        let _ = c
            .create_response(&ctx.http, CreateInteractionResponse::Acknowledge)
            .await;
        // A delete asked for in the owner's DM runs with the owner's token;
        // only the owner can click there.
        let access = self.config.access(pending.requester, c.guild_id.is_none());
        let (ok, output) = tool::run_cli(&self.config, access, &pending.args).await;
        let _ = self.store.finish_delete(id, ok, &output);
        tracing::info!(delete = id, by = c.user.id.get(), ok, "delete confirmed");
        let result = if ok {
            format!("`{call}`\nDeleted, confirmed by {who}.")
        } else {
            let first: String = output.lines().take(3).collect::<Vec<_>>().join(" ");
            format!(
                "`{call}`\nThe delete failed: {}",
                first.chars().take(300).collect::<String>()
            )
        };
        let edit = EditMessage::new()
            .content(result)
            .components(vec![])
            .allowed_mentions(CreateAllowedMentions::new());
        if let Err(e) = c
            .channel_id
            .edit_message(&ctx.http, c.message.id, edit)
            .await
        {
            tracing::error!(error = %e, "could not update the delete message");
        }
    }

    /// Runs the agent for a message and posts the reply in `channel`.
    async fn answer(&self, ctx: &Context, msg: &Message, channel: ChannelId) {
        let user = msg.author.id.get();
        let bot_id = self.bot_id.load(Ordering::Relaxed);
        let text = text::clean(&msg.content, bot_id, &mention_names(msg));
        let reply_to = (channel == msg.channel_id).then_some(msg);
        if text.is_empty() {
            say(
                ctx,
                channel,
                reply_to,
                "Yes? Ask me about tasks or meetings.",
            )
            .await;
            return;
        }
        // Admit first, in one transaction, so a burst cannot pass the limit;
        // then queue for the conversation before any other Discord call.
        let limit =
            (!self.is_owner(msg.author.id)).then_some(self.config.agent.runs_per_user_per_hour);
        let run_id = match self
            .store
            .admit(user, &msg.author.name, channel.get(), limit)
        {
            Ok(Some(id)) => id,
            Ok(None) => {
                let limit = self.config.agent.runs_per_user_per_hour;
                say(
                    ctx,
                    channel,
                    reply_to,
                    &format!("That's {limit} messages this hour; try again a little later."),
                )
                .await;
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "admission");
                return;
            }
        };
        let lock = self.lock(channel.get());
        let _turn = lock.lock().await;
        let _ = msg.react(&ctx.http, '👀').await;
        let Ok(_slot) = self.runs.acquire().await else {
            return;
        };
        let typing = channel.start_typing(&ctx.http);
        let dm = msg.guild_id.is_none();
        let speaker = Speaker {
            user_id: user,
            username: &msg.author.name,
            display_name: &display_name(msg),
            dm,
        };
        // The owner's token only in the owner's own DM: nobody else writes
        // in that conversation, so nothing it reads reaches anyone else.
        let access = self.config.access(user, dm);
        let instructions = match access {
            Access::Work => &self.instructions,
            Access::Owner => &self.owner_instructions,
        };
        let prompt = prompt::turn(&self.config, &speaker, &text);
        let session = self
            .store
            .conversation(channel.get())
            .ok()
            .flatten()
            .flatten();
        let run = agent::answer(
            &self.codex,
            &self.config,
            access,
            instructions,
            session.as_deref(),
            &prompt,
            false,
        )
        .await;
        typing.stop();
        self.record(run_id, user, channel, &run);
        let ok = match (&run.failure, &run.reply) {
            (None, Some(reply)) => {
                for (i, part) in text::split(reply).iter().enumerate() {
                    say(ctx, channel, if i == 0 { reply_to } else { None }, part).await;
                }
                true
            }
            (failure, _) => {
                let ran = run.calls.iter().filter(|c| c.outcome == "ran").count();
                let message = failure_message(failure.as_deref().unwrap_or("no reply"), ran);
                say(ctx, channel, reply_to, &message).await;
                false
            }
        };
        for args in &run.confirms {
            self.ask_to_confirm(ctx, channel, run_id, user, args).await;
        }
        let _ = msg.delete_reaction(&ctx.http, None, '👀').await;
        let _ = msg.react(&ctx.http, if ok { '✅' } else { '❌' }).await;
    }

    /// Logs a run, its calls, and the session to continue.
    fn record(&self, run_id: i64, user: u64, channel: ChannelId, run: &Run) {
        let _ = self
            .store
            .set_session(channel.get(), run.session.as_deref());
        for call in &run.calls {
            let _ = self.store.tool_call(run_id, &call.args, call.outcome);
        }
        let _ = self.store.end_run(
            run_id,
            RunEnd {
                status: if run.failure.is_none() {
                    "ok"
                } else {
                    "failed"
                },
                error: run.failure.as_deref(),
                input_tokens: run.input_tokens,
                output_tokens: run.output_tokens,
            },
        );
        match &run.failure {
            None => tracing::info!(
                user,
                channel = channel.get(),
                calls = run.calls.len(),
                "answered"
            ),
            Some(f) => tracing::error!(
                user,
                channel = channel.get(),
                calls = run.calls.len(),
                failure = f.as_str(),
                "answer failed"
            ),
        }
    }

    async fn ask_to_confirm(
        &self,
        ctx: &Context,
        channel: ChannelId,
        run_id: i64,
        user: u64,
        args: &[String],
    ) {
        let id = match self.store.add_delete(run_id, user, args) {
            Ok(id) => id,
            Err(e) => {
                tracing::error!(error = %e, "could not save the delete");
                return;
            }
        };
        let buttons = CreateActionRow::Buttons(vec![
            CreateButton::new(format!("{CONFIRM_DELETE}{id}"))
                .label("Delete")
                .style(ButtonStyle::Danger),
            CreateButton::new(format!("{CANCEL_DELETE}{id}"))
                .label("Cancel")
                .style(ButtonStyle::Secondary),
        ]);
        let m = CreateMessage::new()
            .content(format!(
                "Confirm this delete? `{}`\nOnly <@{user}> can confirm it.",
                tool::display(args)
            ))
            .components(vec![buttons])
            .allowed_mentions(CreateAllowedMentions::new());
        if let Err(e) = channel.send_message(&ctx.http, m).await {
            tracing::error!(error = %e, "could not ask to confirm a delete");
        }
    }
}

#[serenity::async_trait]
impl EventHandler for Handler {
    async fn ready(&self, ctx: Context, ready: Ready) {
        self.bot_id.store(ready.user.id.get(), Ordering::Relaxed);
        tracing::info!(bot = %ready.user.name, guilds = ready.guilds.len(), "connected");
        for g in &ready.guilds {
            self.leave_if_foreign(&ctx, g.id).await;
        }
    }

    async fn guild_create(&self, ctx: Context, guild: Guild, _is_new: Option<bool>) {
        self.leave_if_foreign(&ctx, guild.id).await;
    }

    async fn message(&self, ctx: Context, msg: Message) {
        if msg.author.bot || msg.webhook_id.is_some() {
            return;
        }
        let bot_id = self.bot_id.load(Ordering::Relaxed);
        if bot_id == 0 {
            return;
        }
        let target = match msg.guild_id {
            Some(g) if self.allowed(g) => self.guild_target(&ctx, &msg, bot_id).await,
            Some(_) => None,
            None => self.on_dm(&ctx, &msg).await,
        };
        if let Some(channel) = target {
            self.answer(&ctx, &msg, channel).await;
        }
    }

    async fn interaction_create(&self, ctx: Context, interaction: Interaction) {
        if let Interaction::Component(c) = interaction {
            self.on_button(&ctx, &c).await;
        }
    }
}

fn mention_names(msg: &Message) -> Vec<(u64, String)> {
    msg.mentions
        .iter()
        .map(|u| (u.id.get(), u.global_name.clone().unwrap_or(u.name.clone())))
        .collect()
}

fn display_name(msg: &Message) -> String {
    msg.member
        .as_ref()
        .and_then(|m| m.nick.clone())
        .or_else(|| msg.author.global_name.clone())
        .unwrap_or_else(|| msg.author.name.clone())
}

async fn ephemeral(ctx: &Context, c: &ComponentInteraction, content: &str) {
    let reply = CreateInteractionResponseMessage::new()
        .content(content)
        .ephemeral(true);
    let _ = c
        .create_response(&ctx.http, CreateInteractionResponse::Message(reply))
        .await;
}

/// Posts a message that mentions nobody, as a reply when `reply_to` is set
/// (and as a plain message if that message is gone).
async fn say(ctx: &Context, channel: ChannelId, reply_to: Option<&Message>, content: &str) {
    let plain = || {
        CreateMessage::new()
            .content(content)
            .allowed_mentions(CreateAllowedMentions::new())
    };
    if let Some(r) = reply_to
        && channel
            .send_message(&ctx.http, plain().reference_message(r))
            .await
            .is_ok()
    {
        return;
    }
    if let Err(e) = channel.send_message(&ctx.http, plain()).await {
        tracing::error!(channel = channel.get(), error = %e, "could not send");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dms_need_the_owner_or_an_approval() {
        assert_eq!(dm_route(true, DmAccess::Unknown), DmRoute::Run);
        assert_eq!(dm_route(true, DmAccess::Denied), DmRoute::Run);
        assert_eq!(dm_route(false, DmAccess::Approved), DmRoute::Run);
        assert_eq!(dm_route(false, DmAccess::Unknown), DmRoute::Wait);
        assert_eq!(dm_route(false, DmAccess::Pending), DmRoute::Wait);
        assert_eq!(dm_route(false, DmAccess::Denied), DmRoute::Ignore);
    }

    #[test]
    fn messages_for_the_bot() {
        let bot = 1;
        // Anywhere: a mention, or a reply to the bot (even tagging others).
        assert!(addressed(&[1], None, bot, false));
        assert!(addressed(&[7], Some(1), bot, false));
        assert!(!addressed(&[], None, bot, false));
        assert!(!addressed(&[7], None, bot, false));
        // In a followed thread: anything not addressed only to others.
        assert!(addressed(&[], None, bot, true));
        assert!(!addressed(&[7], None, bot, true));
        assert!(!addressed(&[], Some(7), bot, true));
        assert!(addressed(&[1, 7], None, bot, true));
    }

    #[test]
    fn failures_read_plainly() {
        assert!(failure_message("You've hit your usage limit", 0).contains("usage limit"));
        assert!(failure_message("401 Unauthorized", 0).contains("sign Codex in"));
        assert!(failure_message("no answer within 300s", 0).contains("too long"));
        let m = failure_message("codex exited with 1: secret path /var/lib", 2);
        assert!(!m.contains("/var/lib"));
        assert!(m.contains("2 Atrium calls ran"));
    }
}
