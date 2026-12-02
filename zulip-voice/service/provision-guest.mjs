/**
 * Creates (or repairs) one guest's voice identity on Zulip and writes the guest's key file. Idempotent. Never prints a key.
 *   node provision-guest.mjs <guest-channel-name> [--dir DIR]
 * Uses the human's zuliprc (owner) to: create a generic bot `voice-<channel>` owned by the human and make it a guest (role 600: it can read only the channels it is subscribed
 * to); create the private relay channel `voice-relay-<channel>` (invite-only, no shared history) with the bot and the relay bot as its only subscribers; subscribe the bot to the
 * guest's agent channel. Writes DIR/<channel>.zuliprc (mode 600): the file the guest pastes into the web app, plus a `[voice]` section the relay reads.
 * Why a bot: the guest has no Zulip account yet (an account would be created by an invitation email). Posts from this key appear as the bot "<name> (voice)".
 * When the guest's real account exists, make it a guest (a real account has no owner, so no ownership step), subscribe it to the same two channels, and put its email and key in the same file.
 */
import {readFile, writeFile, mkdir, chmod} from 'node:fs/promises';
import {resolve} from 'node:path';

const HOME = process.env.HOME;
const [channelName] = process.argv.slice(2).filter(a => !a.startsWith('--'));
const dir = process.argv.includes('--dir') ? process.argv[process.argv.indexOf('--dir') + 1] : HOME + '/.config/zulip-voice/guests';
if (!/^guest-[0-9a-z]+$/.test(channelName ?? '')) { console.error('usage: provision-guest.mjs guest-<id> [--dir DIR]'); process.exit(2); }

const ini = Object.fromEntries((await readFile(HOME + '/.config/zulip-voice/zuliprc', 'utf8')).split('\n').map(l => l.match(/^\s*(email|key|site)\s*=\s*(.+?)\s*$/)).filter(Boolean).map(m => [m[1], m[2]]));
const relayEnv = Object.fromEntries((await readFile(HOME + '/.config/zulip-voice/relay-bot.env', 'utf8')).split('\n').map(l => l.match(/^(\w+)=(.*)$/)).filter(Boolean).map(m => [m[1], m[2]]));
const site = new URL(ini.site).origin;
const call = async (auth, method, path, fields = {}) => {
  const form = new URLSearchParams(Object.entries(fields).map(([k, v]) => [k, typeof v === 'string' ? v : JSON.stringify(v)]));
  const r = await fetch(site + '/api/v1/' + path + (method === 'GET' ? '?' + form : ''), {method, headers: {Authorization: 'Basic ' + Buffer.from(auth.join(':')).toString('base64')}, body: method === 'GET' ? undefined : form, redirect: 'error'});
  const d = await r.json();
  if (d.result !== 'success') throw Error(`${method} ${path}: ${d.code ?? r.status} ${d.msg ?? ''}`);
  return d;
};
const owner = (...a) => call([ini.email, ini.key], ...a);

const me = await owner('GET', 'users/me');
if (me.role > 200) throw Error('the human key is not an administrator');
const relayBot = (await call([relayEnv.ZULIP_BOT_EMAIL, relayEnv.ZULIP_BOT_API_KEY], 'GET', 'users/me')).user_id;
const streams = (await owner('GET', 'streams', {include_all: true})).streams;
const channel = streams.find(s => s.name === channelName);
if (!channel || !channel.invite_only) throw Error(`private channel ${channelName} not found`);

const short = 'voice-' + channelName;
const file = resolve(dir, channelName + '.zuliprc');
const botName = `${channelName} (voice)`;
const members0 = (await owner('GET', 'users')).members;
let bot;
const existing = members0.find(m => m.is_bot && m.full_name === botName);
if (existing) {   // a repair run: keep the key in the existing file if it still works (the guest may already have it), else make a new one
  bot = {user_id: existing.user_id, username: existing.email};
  const old = await readFile(file, 'utf8').then(t => t.match(/^key=(.+)$/m)?.[1], () => null);
  if (old && (await call([bot.username, old], 'GET', 'users/me').then(() => true, () => false))) bot.api_key = old;
  else bot.api_key = (await owner('POST', `bots/${bot.user_id}/api_key/regenerate`)).api_key;
} else {
  await owner('POST', 'bots', {full_name: botName, short_name: short, bot_type: 1});
  bot = (await owner('GET', 'bots')).bots.find(b => b.full_name === botName);
  bot.user_id = (await owner('GET', 'users')).members.find(m => m.email === bot.username)?.user_id;   // the bot list has no ids
}
if (!bot?.api_key || !bot.user_id) throw Error('bot has no key or id');
await owner('PATCH', 'users/' + bot.user_id, {role: 600});
// Zulip lets a bot post in every channel its OWNER is subscribed to, whatever the bot's own role. The human owns nothing here: the bot is owned by another administrator account that
// is subscribed to no channel (public ones are left, private ones cannot be left by us: refuse), so the bot can post only in the two channels it is subscribed to.
const members = (await owner('GET', 'users')).members;
const ownerAccount = members.find(m => !m.is_bot && m.is_active && m.user_id !== me.user_id && m.role <= 200);
if (!ownerAccount) throw Error('no second administrator account to own the guest bots');
const allStreams = (await owner('GET', 'streams', {include_all: true})).streams;
const subscribedTo = [];
for (const st of allStreams) if ((await owner('GET', `users/${ownerAccount.user_id}/subscriptions/${st.stream_id}`)).is_subscribed) subscribedTo.push(st);
if (subscribedTo.some(st => st.invite_only)) throw Error(`bot owner ${ownerAccount.user_id} is in a private channel: ${subscribedTo.filter(st => st.invite_only).map(st => st.name)}`);
if (subscribedTo.length) await owner('DELETE', 'users/me/subscriptions', {subscriptions: subscribedTo.map(st => st.name), principals: [ownerAccount.user_id]});
const patched = await fetch(site + '/api/v1/bots/' + bot.user_id, {method: 'PATCH', headers: {Authorization: 'Basic ' + Buffer.from(ini.email + ':' + ini.key).toString('base64')}, body: new URLSearchParams({bot_owner_id: String(ownerAccount.user_id)})});
if (!patched.ok) throw Error('cannot set the bot owner: ' + await patched.text());

const relayName = 'voice-relay-' + channelName;
let relay = streams.find(s => s.name === relayName);
if (!relay) {
  await owner('POST', 'users/me/subscriptions', {subscriptions: [{name: relayName, description: `voice relay of ${channelName} only`}], principals: [bot.user_id, relayBot], invite_only: true, history_public_to_subscribers: false});
  relay = (await owner('GET', 'streams', {include_all: true})).streams.find(s => s.name === relayName);
}   // an existing relay channel is kept as it is: the human is not subscribed to it and cannot add subscribers to a private channel; the final check below proves the guest is in it
await owner('POST', 'users/me/subscriptions', {subscriptions: [{name: channelName}], principals: [bot.user_id]});

const guest = await call([bot.username, bot.api_key], 'GET', 'users/me');
if (guest.role !== 600) throw Error('the bot is not a guest');
if (guest.bot_owner_id === me.user_id) throw Error('the bot is still owned by the human');
const gSubs = (await call([bot.username, bot.api_key], 'GET', 'users/me/subscriptions')).subscriptions.map(x => x.stream_id).sort();
if (gSubs.join() !== [channel.stream_id, relay.stream_id].sort().join()) throw Error('guest subscriptions are not exactly its two channels: ' + gSubs);
await mkdir(dir, {recursive: true, mode: 0o700});
await writeFile(file, `[api]\nemail=${bot.username}\nkey=${bot.api_key}\nsite=${site}\n\n[voice]\nname=${channelName}\nuser_id=${bot.user_id}\nchannel_id=${channel.stream_id}\nrelay_stream_id=${relay.stream_id}\n`, {mode: 0o600});
await chmod(file, 0o600);
console.log(`${channelName}: bot ${bot.user_id} (guest role), agent channel ${channel.stream_id}, relay channel ${relay.stream_id}, key file ${file}`);
