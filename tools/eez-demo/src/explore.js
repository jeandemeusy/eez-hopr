"use strict";
// The explorer: hash routes over the verified state of the home page and the history endpoints.

let latest = null, params = null, shownRoute = null, loading = false, again = false;

const lower = a => String(a ?? "").toLowerCase();
const nodes = () => verified?.nodes ?? [];
const nodeOf = a => nodes().find(n => lower(n.address) === lower(a));
const nodeById = id => nodes().find(n => n.keyId === id);
const nameOf = a => nodeOf(a)?.name || (a ? short(a) : "–");
const channelById = id => verified?.channels.find(c => lower(c.id) === lower(id));
const channelName = id => {
  const c = channelById(id);
  return c ? `${nodeById(c.source)?.name} → ${nodeById(c.destination)?.name}` : short(id);
};

const link = (href, text, cls = "") => `<a class="${cls}" href="${href}">${text}</a>`;
const account = a => a ? link(`#/account/${lower(a)}`, esc(nameOf(a))) : "–";
const channelLink = (id, text) => link(`#/channel/${lower(id)}`, text ?? esc(channelName(id)));
const txLink = tx => tx ? `<a class="mono" href="#/tx/${tx}" title="${tx}">${short(tx)}</a>` : "–";
const pathRoute = (s, r, d) => `#/path/${lower(s)}/${r ? lower(r) : "-"}/${lower(d)}`;
const pathText = p => [p.sender, p.relay, p.recipient].filter(Boolean).map(account).join('<i class="to">→</i>');

const SOURCES = {
  v: ["verified", "Checked against storage proofs"],
  l: ["logs", "Read from on-chain event logs, which are not proven"],
  s: ["simulated", "Packets and tickets are simulated off chain by the traffic generator"],
  n: ["node", "As the node reports it, not proven"],
};
const src = (key, extra = "") => `<span class="src ${key}" title="${SOURCES[key][1]}${extra}">${SOURCES[key][0]}</span>`;
const proven = () => src("v", verified ? ` at block ${verified.block}` : "");

const clock = ms => new Date(ms).toLocaleTimeString("en-GB");
const hopr = v => v == null ? "–" : `${num(v, 4)} HOPR`;
const percent = (part, whole) => whole ? `${num(100 * part / whole, 1)}%` : "–";

const card = (title, source, body, cls = "") => `<section class="panel card ${cls}"><div class="head"><span class="label">${title}</span>${source}</div>${body}</section>`;
const facts = rows => `<dl class="facts">${rows.map(([k, v]) => `<dt>${k}</dt><dd>${v}</dd>`).join("")}</dl>`;
const stat = (label, value, sub = "") => `<div class="kpi"><div class="label">${label}</div><div class="value">${value}</div><div class="sub">${sub}</div></div>`;
const stats = (...items) => `<div class="kpis auto">${items.join("")}</div>`;
const table = (heads, rows, empty = "nothing yet") => `<div class="scroll"><table class="data"><thead><tr>${heads.map(h => `<th>${h}</th>`).join("")}</tr></thead><tbody>${rows.length ? rows.join("") : `<tr><td class="muted" colspan="${heads.length}">${empty}</td></tr>`}</tbody></table></div>`;
const row = (cells, href) => `<tr${href ? ` data-href="${href}"` : ""}>${cells.map(c => `<td>${c}</td>`).join("")}</tr>`;
const title = (text, sub = "") => `<div class="title"><h2>${text}</h2><span class="muted">${sub}</span></div>`;

const badge = p => p.winning
  ? `<span class="badge ${p.state}">${p.state}</span>`
  : `<span class="badge ${p.relay ? "lost" : "none"}">${p.relay ? "lost" : "no ticket"}</span>`;

const PACKET_HEADS = ["Packet", "Time", "Path", "Hops", "Ticket", "Value", "Result", "Redemption", ""];
const packetRow = p => row([
  link(`#/packet/${p.id}`, "#" + p.id),
  `<span title="L2 block ${p.block}">${clock(p.at)}</span>`,
  pathText(p),
  p.relay ? 2 : 1,
  p.channel ? channelLink(p.channel, `${esc(channelName(p.channel))} #${p.ticketIndex}`) : "–",
  p.value == null ? "–" : num(p.value, 4),
  badge(p),
  p.tx ? `${txLink(p.tx)}${p.txBlock ? ` <span class="muted">block ${p.txBlock}</span>` : ""}` : "–",
  link(pathRoute(p.sender, p.relay, p.recipient), "path", "quiet"),
], `#/packet/${p.id}`);
const packetTable = items => table(PACKET_HEADS, items.map(packetRow), "no packets match");

const EVENT_HEADS = ["Block", "Age", "Event", "Amount", "Ticket", "Balance after", "Transaction"];
const eventRow = e => row([
  e.block,
  `<span data-at="${e.at || 0}">${ago(e.at)}</span>`,
  e.channel ? channelLink(e.channel, esc(e.text)) : esc(e.text),
  e.amount == null ? "–" : num(e.amount, 4),
  e.ticketIndex == null ? "–" : "#" + e.ticketIndex,
  e.balance == null ? "–" : num(e.balance, 4),
  txLink(e.tx),
]);

async function get(url) {
  const r = await fetch(url, {signal: AbortSignal.timeout(15000)});
  if (!r.ok) throw new Error(await r.text());
  return r.json();
}
const query = object => new URLSearchParams(Object.entries(object).filter(([, v]) => v !== "" && v != null)).toString();

function channelRows(channels, peer) {
  return channels.map(c => {
    const other = nodeById(c[peer]);
    return row([
      channelLink(c.id, esc(other?.name ?? "#" + c[peer])),
      `<span class="badge ${c.status === "closed" ? "none" : c.status === "open" ? "redeemed" : "pending"}">${c.status === "pendingToClose" ? "closing" : c.status}</span>`,
      num(c.balance, 4), c.ticketIndex, c.epoch,
    ], `#/channel/${lower(c.id)}`);
  });
}
const CHANNEL_HEADS = peer => [peer, "Status", "Balance (HOPR)", "Next ticket", "Epoch"];
const openFirst = list => [...list].sort((a, b) => (a.status === "closed") - (b.status === "closed"));

function sparkline(points) {
  if (points.length < 2) return `<p class="empty">not enough history</p>`;
  const w = 600, h = 120, from = points[0][0], to = points[points.length - 1][0];
  const max = Math.max(1e-9, ...points.map(p => p[1]));
  const x = b => (b - from) / Math.max(1, to - from) * w, y = v => h - 4 - v / max * (h - 12);
  // Steps: the balance stays until the next event.
  let d = `M${x(from)},${y(points[0][1])}`;
  for (const [b, v] of points.slice(1)) d += ` H${x(b).toFixed(1)} V${y(v).toFixed(1)}`;
  return `<div class="chart"><svg viewBox="0 0 ${w} ${h}" preserveAspectRatio="none"><path class="spark" d="${d}"/></svg><div class="axis"><span>block ${from}</span><span>highest ${num(max, 2)} HOPR</span><span>block ${to}</span></div></div>`;
}

function activity(buckets) {
  if (!buckets.length) return `<p class="empty">no packets yet</p>`;
  const w = 600, h = 120, first = buckets[0].at, last = buckets[buckets.length - 1].at;
  const step = buckets.length > 1 ? Math.min(...buckets.slice(1).map((b, i) => b.at - buckets[i].at)) : 1;
  const slots = (last - first) / step + 1, width = w / slots;
  const max = Math.max(...buckets.map(b => b.packets));
  const bar = (b, v, cls) => `<rect class="${cls}" x="${((b.at - first) / step * width).toFixed(2)}" y="${h - v / max * (h - 8)}" width="${Math.max(1, width - 1).toFixed(2)}" height="${v / max * (h - 8)}"><title>${clock(b.at * 1000)}: ${b.packets} packets, ${b.winners} winning</title></rect>`;
  return `<div class="chart"><svg viewBox="0 0 ${w} ${h}" preserveAspectRatio="none">${buckets.map(b => bar(b, b.packets, "all") + bar(b, b.winners, "won")).join("")}</svg><div class="axis"><span>${clock(first * 1000)}</span><span>up to ${max} packets per ${step}s, winners in white</span><span>${clock(last * 1000)}</span></div></div>`;
}

// A still graph with one path drawn over the channels.
function pathGraph(route) {
  if (!verified) return "";
  const w = 420, h = 300, list = nodes(), at = new Map();
  list.forEach((n, i) => {
    const a = 2 * Math.PI * i / list.length - Math.PI / 2;
    at.set(n.keyId, [w / 2 + (w / 2 - 60) * Math.cos(a), h / 2 + (h / 2 - 40) * Math.sin(a)]);
  });
  const faint = verified.channels.filter(c => c.status !== "closed").map(c => `<path class="faint" d="${curve(at.get(c.source), at.get(c.destination)).d}"/>`).join("");
  const hops = route.filter(Boolean).map(a => nodeOf(a)?.keyId);
  const lit = hops.slice(1).map((b, i) => {
    if (!at.has(hops[i]) || !at.has(b)) return "";
    const c = curve(at.get(hops[i]), at.get(b));
    const angle = Math.atan2(c.to[1] - c.my, c.to[0] - c.mx) * 180 / Math.PI;
    return `<path class="lit" d="${c.d}"/><path class="head-arrow" d="M-10,-5 L0,0 L-10,5 z" transform="translate(${c.to}) rotate(${angle})"/>`;
  }).join("");
  const dots = list.map(n => {
    const [x, y] = at.get(n.keyId);
    return `<a href="#/account/${lower(n.address)}"><circle class="${hops.includes(n.keyId) ? "on" : ""}" cx="${x}" cy="${y}" r="15"/><text class="initial" x="${x}" y="${y + 4}">${esc(n.name.charAt(0).toUpperCase())}</text><text x="${x}" y="${y + 28}">${esc(n.name)}</text></a>`;
  }).join("");
  return `<svg class="pathgraph" viewBox="0 0 ${w} ${h}">${faint}${lit}${dots}</svg>`;
}

const options = (selected, extra = []) => [...extra, ...nodes().map(n => [lower(n.address), n.name])]
  .map(([v, t]) => `<option value="${v}"${lower(selected) === v ? " selected" : ""}>${esc(t)}</option>`).join("");
const select = (name, label, html) => `<label>${label}<select name="${name}">${html}</select></label>`;
const input = (name, label, value, hint) => `<label>${label}<input name="${name}" inputmode="numeric" placeholder="${hint}" value="${esc(value ?? "")}"></label>`;

const PERIODS = [["", "all time"], ["60", "last minute"], ["300", "last 5 minutes"], ["3600", "last hour"]];

// Each view has a fixed shell, built when the route changes, and a body that is refreshed.
const VIEWS = {
  accounts: {
    async body() {
      const s = await get("/api/summary");
      const by = list => new Map(list.map(g => [g.relay, g]));
      const sent = by(s.senders), relayed = by(s.relays), received = by(s.recipients);
      const rows = nodes().map(n => {
        const a = lower(n.address), own = verified.channels.filter(c => c.status !== "closed");
        return row([
          link(`#/account/${a}`, esc(n.name)), n.keyId, `<span class="mono muted">${short(a)}</span>`,
          num(n.balance), `${own.filter(c => c.source === n.keyId).length} / ${own.filter(c => c.destination === n.keyId).length}`,
          num(sent.get(a)?.packets ?? 0), num(relayed.get(a)?.packets ?? 0), num(received.get(a)?.packets ?? 0),
          num(relayed.get(a)?.winners ?? 0), num(relayed.get(a)?.paid ?? 0, 4),
        ], `#/account/${a}`);
      });
      return title("Accounts", `${nodes().length} key bindings`) + card("Nodes", `<span>${proven()} balance, channels ${src("s")} packets</span>`,
        table(["Node", "Key id", "Chain key", "HOPR", "Open out / in", "Sent", "Relayed", "Received", "Won tickets", "HOPR earned"], rows), "fill");
    },
  },

  account: {
    async body(address) {
      const n = nodeOf(address);
      if (!n) return title("Unknown account", esc(address));
      const [d, recent] = await Promise.all([get(`/api/account/${lower(address)}`), get(`/api/packets?${query({account: address, limit: 12})}`)]);
      const out = openFirst(verified.channels.filter(c => c.source === n.keyId));
      const into = openFirst(verified.channels.filter(c => c.destination === n.keyId));
      return title(esc(n.name), `key id ${n.keyId}`)
        + stats(
          stat("HOPR balance", num(n.balance), proven()),
          stat("Gas balance", d.gas ? esc(num(parseFloat(d.gas), 3)) : "–", src("n")),
          stat("Sent", num(d.sent.packets), `${num(d.sentDirect)} direct · ${num(d.sent.relayed)} relayed ${src("s")}`),
          stat("Relayed", num(d.relayed.packets), `${num(d.received.packets)} received ${src("s")}`),
          stat("Tickets", num(d.relayed.packets), `received, ${num(d.sent.relayed)} issued ${src("s")}`),
          stat("Won", num(d.relayed.winners), `${num(d.relayed.redeemed)} redeemed, ${num(d.relayed.pending)} pending`),
          stat("Earned", num(d.relayed.paid, 2), `paid ${num(d.sent.paid, 2)} HOPR ${src("s")}`),
        )
        + `<div class="cols">`
        + card("Identity", proven(), facts([
          ["Chain key", copy(n.address, true)], ["Packet key", copy(n.packetKey, true)],
          ["Multiaddress", `<span class="mono">${esc(n.multiaddr ?? "none")}</span>`],
          ["On chain in all", `${num(d.chain.redemptions)} redemptions, ${num(d.chain.earned, 4)} HOPR ${src("l")}`],
        ]))
        + card("Outgoing channels", proven(), table(CHANNEL_HEADS("To"), channelRows(out, "destination")))
        + card("Incoming channels", proven(), table(CHANNEL_HEADS("From"), channelRows(into, "source")))
        + `</div>`
        + card("Recent packets", `<span>${link(`#/packets?account=${lower(address)}`, "all packets", "quiet")} ${src("s")}</span>`, packetTable(recent.items))
        + card("Recent activity on chain", src("l"), table(EVENT_HEADS, d.events.slice(0, 25).map(eventRow)));
    },
  },

  channels: {
    async body() {
      const s = await get("/api/summary");
      const by = new Map(s.channels.map(g => [g.relay, g]));
      const rows = openFirst(verified.channels).map(c => {
        const g = by.get(lower(c.id));
        return row([
          channelLink(c.id), c.status === "pendingToClose" ? "closing" : c.status, num(c.balance, 4), c.ticketIndex, c.epoch,
          num(g?.packets ?? 0), num(g?.winners ?? 0), percent(g?.winners ?? 0, g?.packets ?? 0), num(g?.paid ?? 0, 4),
        ], `#/channel/${lower(c.id)}`);
      });
      return title("Channels", `${verified.openChannels} open or closing, ${verified.channels.length} ever`)
        + card("Payment channels", `<span>${proven()} state ${src("s")} tickets</span>`,
          table(["Channel", "Status", "Balance (HOPR)", "Next ticket", "Epoch", "Tickets", "Won", "Share", "HOPR paid"], rows), "fill");
    },
  },

  channel: {
    async body(id) {
      const [d, recent] = await Promise.all([get(`/api/channel/${lower(id)}`), get(`/api/packets?${query({channel: id, limit: 25})}`)]);
      const c = channelById(id), t = d.tickets, prob = latest?.batches?.[0]?.winProb;
      const source = c && nodeById(c.source), destination = c && nodeById(c.destination);
      return title(c ? `${esc(source.name)} → ${esc(destination.name)}` : "Channel", `channel ${copy(id)}`)
        + stats(
          stat("Status", c ? (c.status === "pendingToClose" ? "closing" : c.status) : "–", c?.closureTime ? `closable ${clock(c.closureTime * 1000)}` : proven()),
          stat("Balance", c ? num(c.balance, 2) : "–", "HOPR " + proven()),
          stat("Next ticket", c ? c.ticketIndex : "–", `epoch ${c?.epoch ?? "–"} ${proven()}`),
          stat("Tickets", num(t.packets), `packets relayed ${src("s")}`),
          stat("Winning share", percent(t.winners, t.packets), `${num(t.winners)} won, configured ${prob ? num(prob * 100) + "%" : "–"}`),
          stat("Redeemed", num(t.redeemed), `${num(t.pending)} pending`),
          stat("Paid", num(t.paid, 2), `HOPR ${src("s")}`),
        )
        + `<div class="cols two">`
        + card("Endpoints", proven(), facts(c ? [
          ["From", `${account(source.address)} ${copy(source.address)}`], ["To", `${account(destination.address)} ${copy(destination.address)}`],
          ["Paths", link(`#/path/${lower(source.address)}/${lower(destination.address)}/*`, `packets relayed by ${esc(destination.name)}`)],
        ] : [["Channel", "not in the verified state"]]))
        + card("Balance over time", src("l"), sparkline(d.balances))
        + `</div>`
        + card("History", src("l"), table(EVENT_HEADS, d.events.map(eventRow)))
        + card("Tickets issued on this channel", `<span>${link(`#/packets?channel=${lower(id)}`, "all packets", "quiet")} ${src("s")}</span>`, packetTable(recent.items));
    },
  },

  packets: {
    shell() {
      const q = params;
      return title("Packets", "simulated off chain, only winning tickets reach it " + src("s"))
        + `<form class="filters" id="filters">`
        + select("sender", "Sender", options(q.get("sender"), [["", "any"]]))
        + select("relay", "Relay", options(q.get("relay"), [["", "any"], ["-", "none"]]))
        + select("recipient", "Recipient", options(q.get("recipient"), [["", "any"]]))
        + select("kind", "Kind", [["", "all"], ["direct", "direct"], ["relayed", "relayed"]].map(([v, t]) => `<option value="${v}"${(q.get("kind") ?? "") === v ? " selected" : ""}>${t}</option>`).join(""))
        + select("period", "Time", PERIODS.map(([v, t]) => `<option value="${v}"${(q.get("period") ?? "") === v ? " selected" : ""}>${t}</option>`).join(""))
        + input("fromBlock", "From block", q.get("fromBlock"), "any")
        + input("toBlock", "To block", q.get("toBlock"), "any")
        + `<label class="check"><input type="checkbox" name="winning"${q.get("winning") ? " checked" : ""}> winning only</label>`
        + `<a class="quiet" href="#/packets">clear</a></form><div id="vbody" class="grow"></div>`;
    },
    async body() {
      const q = Object.fromEntries(params);
      const period = Number(q.period);
      delete q.period;
      if (period) q.from = Math.floor(Date.now() / 1000) - period;
      const d = await get(`/api/packets?${query(q)}`);
      const newer = new URLSearchParams(params);
      newer.delete("before");
      const older = new URLSearchParams(params);
      older.set("before", d.next);
      // A channel or account filter comes from a link, so it has no select.
      const fixed = q.channel ? `channel ${channelName(q.channel)} · ` : q.account ? `account ${nameOf(q.account)} · ` : "";
      return card(`${esc(fixed)}${num(d.total)} packets`,
        `<span class="pager">${q.before ? link(`#/packets?${newer}`, "newest") : "live"} ${d.next ? link(`#/packets?${older}`, "older →") : ""}</span>`,
        packetTable(d.items), "fill");
    },
  },

  packet: {
    async body(id) {
      const d = await get(`/api/packet/${Number(id)}`), p = d.packet;
      if (!p) return title(`Packet #${esc(id)}`, "not found: only the latest packets are kept");
      return title(`Packet #${p.id}`, `${clock(p.at)} · L2 block ${p.block}`)
        + `<div class="cols two">`
        + card("Path", src("s"), facts([
          ["Path", pathText(p)], ["Hops", p.relay ? "2, through one relay" : "1, direct"],
          ["History", link(pathRoute(p.sender, p.relay, p.recipient), "all packets on this path")],
        ]) + pathGraph([p.sender, p.relay, p.recipient]))
        + card("Ticket", src("s"), p.channel ? facts([
          ["Channel", channelLink(p.channel)], ["Epoch", p.epoch], ["Index", p.ticketIndex],
          ["Issued by", account(p.sender)], ["To", account(p.relay)], ["Value", hopr(p.value)],
          ["Outcome", badge(p)],
          ["Redemption", p.tx ? `<span class="mono">${copy(p.tx, true)}</span>` : "none"],
          ["In block", p.txBlock ? `${p.txBlock} ${src("l")}` : "–"],
        ]) : `<p class="empty">A direct packet carries no ticket.</p>`)
        + `</div>`
        + (d.events.length ? card("What the redemption did on chain", src("l"), table(EVENT_HEADS, d.events.map(eventRow))) : "");
    },
  },

  tickets: {
    async body() {
      const state = params.get("state") ?? "", before = params.get("before") ?? "";
      const [d, s] = await Promise.all([get(`/api/packets?${query({winning: true, state, before})}`), get("/api/summary")]);
      const tab = (value, label, count) => `<a class="${state === value ? "on" : ""}" href="#/tickets${value ? "?state=" + value : ""}">${label}${count == null ? "" : ` <b>${num(count)}</b>`}</a>`;
      const rows = d.items.map(p => row([
        link(`#/packet/${p.id}`, "#" + p.id), clock(p.at),
        channelLink(p.channel), p.ticketIndex, p.epoch, num(p.value, 4), badge(p), txLink(p.tx), p.txBlock ?? "–",
      ], `#/packet/${p.id}`));
      return title("Winning tickets", "linked to their redemption by channel, epoch and index")
        + `<div class="tabbar">${tab("", "all", s.all.winners)}${tab("pending", "pending", s.all.pending)}${tab("redeemed", "redeemed", s.all.redeemed)}${tab("failed", "failed")}${tab("dropped", "dropped")}</div>`
        + card(`${num(d.total)} tickets · ${num(s.all.paid, 2)} HOPR paid in all`,
          `<span class="pager">${before ? link(`#/tickets${state ? "?state=" + state : ""}`, "newest") : "live"} ${d.next ? link(`#/tickets?${query({state, before: d.next})}`, "older →") : ""} ${src("s")} ${src("l")}</span>`,
          table(["Packet", "Time", "Channel", "Index", "Epoch", "HOPR", "Status", "Redemption", "Block"], rows, "no tickets with this status"), "fill");
    },
  },

  path: {
    // `#/path/sender/relay/recipient`, `-` for direct; `#/path/sender/recipient` for any relay.
    parts(args) {
      if (args.length < 3) return {sender: args[0] ?? "", relay: "", recipient: args[1] ?? ""};
      // `sender/relay/*` asks for every packet a relay carried for a sender.
      return {sender: args[0], relay: args[1], recipient: args[2] === "*" ? "" : args[2]};
    },
    shell(...args) {
      const p = this.parts(args);
      return title("Path history", src("s"))
        + `<form class="filters" id="pathPicker">`
        + select("sender", "Sender", options(p.sender))
        + select("relay", "Relay", options(p.relay, [["", "any"], ["-", "none (direct)"]]))
        + select("recipient", "Recipient", options(p.recipient))
        + `</form><div id="vbody" class="grow"></div>`;
    },
    async body(...args) {
      const p = this.parts(args);
      if (!p.sender || !p.recipient) {
        const recent = p.sender && p.relay ? await get(`/api/packets?${query({sender: p.sender, relay: p.relay, limit: 50})}`) : null;
        return recent ? card(`${num(recent.total)} packets from ${esc(nameOf(p.sender))} through ${esc(nameOf(p.relay))}`, src("s"), packetTable(recent.items))
          : `<p class="empty">Choose a sender and a recipient.</p>`;
      }
      const filter = {sender: p.sender, relay: p.relay, recipient: p.recipient};
      const [d, recent] = await Promise.all([get(`/api/path?${query(filter)}`), get(`/api/packets?${query({...filter, limit: 25})}`)]);
      const t = d.sums;
      const carriers = d.carriers.map(c => row([
        c.relay ? account(c.relay) : "direct",
        num(c.packets), percent(c.packets, t.packets), c.relay ? num(c.winners) : "–", c.relay ? num(c.redeemed) : "–", c.relay ? num(c.paid, 4) : "–",
        link(pathRoute(p.sender, c.relay, p.recipient), "open", "quiet"),
      ], pathRoute(p.sender, c.relay, p.recipient)));
      const shown = p.relay === "-" ? [p.sender, p.recipient] : p.relay ? [p.sender, p.relay, p.recipient] : null;
      return stats(
        stat("Packets", num(t.packets), `${percent(t.packets, d.all)} of all ${num(d.all)}`),
        stat("Relayed", num(t.relayed), `${num(t.packets - t.relayed)} direct`),
        stat("Tickets", num(t.relayed), `${num(t.winners)} winning`),
        stat("Redeemed", num(t.redeemed), `${num(t.pending)} pending`),
        stat("Paid", num(t.paid, 2), "HOPR to relays"),
        stat("First", t.firstAt ? clock(t.firstAt * 1000) : "–", "in the kept history"),
        stat("Last", t.lastAt ? clock(t.lastAt * 1000) : "–", t.lastAt ? ago(t.lastAt) : ""),
      )
        + `<div class="cols two">`
        + card(shown ? "Path" : "Paths used", `<span class="hint">over channels</span>${proven()}`, shown ? pathGraph(shown)
          : pathGraph([p.sender, p.recipient]) + `<p class="hint pad">Line: the two ends. The relays that carried it are listed beside.</p>`)
        + card("Carried by", src("s"), table(["Relay", "Packets", "Share", "Won", "Redeemed", "HOPR paid", ""], carriers, "no packets on this path yet"))
        + `</div>`
        + card("Packets over time", src("s"), activity(d.buckets))
        + card("Latest packets", src("s"), packetTable(recent.items));
    },
  },

  // A transaction leads to the packet it redeemed, else to the channel it changed.
  tx: {
    async body(tx) {
      const hits = await get(`/api/search?${query({q: tx})}`);
      if (hits.length) location.replace(hits[0].route);
      return title("Transaction", copy(tx)) + `<p class="empty">No event or packet of this transaction is kept yet.</p>`;
    },
  },
};

function parseRoute() {
  const [path, search] = location.hash.replace(/^#\/?/, "").split("?");
  const [name, ...args] = path.split("/").filter(Boolean);
  params = new URLSearchParams(search ?? "");
  return VIEWS[name] ? {name, args} : null;
}

async function show() {
  const route = parseRoute(), view = $("view"), home = $("home");
  document.querySelectorAll("nav a").forEach(a => {
    const name = a.dataset.nav, current = route?.name ?? "";
    a.classList.toggle("on", name === current || name === current + "s");
  });
  home.hidden = Boolean(route);
  view.hidden = !route;
  document.body.classList.toggle("exploring", Boolean(route));
  if (!route) { shownRoute = null; return; }
  if (!verified) { view.innerHTML = `<p class="empty">Waiting for the first verified block…</p>`; return; }
  if (loading) { again = true; return; }
  loading = true;
  const page = VIEWS[route.name], key = location.hash;
  try {
    if (key !== shownRoute) {
      view.innerHTML = page.shell ? page.shell(...route.args) : `<div id="vbody" class="grow"></div>`;
      view.scrollTop = 0;
      rendered.vbody = null;
      shownRoute = key;
    }
    const html = await page.body(...route.args);
    // The route may have changed while it loaded.
    if (location.hash === key) {
      // A selection being made in the page is not replaced under the pointer.
      if (!getSelection().toString()) put("vbody", html);
      document.querySelectorAll("#vbody [data-at]").forEach(e => e.textContent = ago(Number(e.dataset.at)));
    }
  } catch (error) {
    console.error(error);
    if ($("vbody")) put("vbody", `<p class="empty">Could not load: ${esc(error.message)}</p>`);
  }
  loading = false;
  if (again) { again = false; show(); }
}

addEventListener("hashchange", show);
setInterval(() => { if (!document.hidden && parseRoute() && !["packet", "tx"].includes(parseRoute().name)) show(); }, 2500);

window.onState = state => {
  latest = state;
  // The first verified state lets a shared link render.
  if (parseRoute() && shownRoute === null && verified) show();
};

$("view").addEventListener("change", e => {
  const form = e.target.form;
  if (!form) return;
  const data = Object.fromEntries(new FormData(form));
  if (form.id === "pathPicker") {
    if (data.sender && data.recipient) location.hash = data.relay
      ? `#/path/${data.sender}/${data.relay}/${data.recipient}` : `#/path/${data.sender}/${data.recipient}`;
    return;
  }
  const next = new URLSearchParams();
  for (const [k, v] of Object.entries(data)) if (v) next.set(k, k === "winning" ? "true" : v);
  location.hash = `#/packets${next.size ? "?" + next : ""}`;
});
$("view").addEventListener("submit", e => e.preventDefault());

// Rows lead to their page, unless a link or a copyable value in them was clicked.
document.addEventListener("click", e => {
  if (e.target.closest("a, .copy, button, input, select")) return;
  const target = e.target.closest("[data-href]");
  if (target) location.hash = target.dataset.href;
});

async function lookup(q) {
  const text = q.trim().toLowerCase(), hits = [];
  if (!text) return hits;
  for (const n of nodes()) {
    const matches = n.name.startsWith(text) || String(n.keyId) === text
      || (text.startsWith("0x") && text.length >= 6 && (lower(n.address).startsWith(text) || lower(n.packetKey).startsWith(text)));
    if (matches) hits.push({label: `account ${n.name} · key id ${n.keyId}`, route: `#/account/${lower(n.address)}`});
  }
  for (const c of verified?.channels ?? []) {
    if (text.startsWith("0x") && text.length >= 6 && lower(c.id).startsWith(text)) hits.push({label: `channel ${channelName(c.id)}`, route: `#/channel/${lower(c.id)}`});
  }
  for (const hit of await get(`/api/search?${query({q: text})}`)) {
    if (!hits.some(h => h.route === hit.route)) hits.push(hit);
  }
  return hits.slice(0, 8);
}

let searched = 0;
$("search").addEventListener("input", async () => {
  const mine = ++searched, value = $("search").value;
  const hits = await lookup(value).catch(() => []);
  if (mine !== searched) return;
  $("hits").hidden = !value.trim();
  $("hits").innerHTML = hits.length ? hits.map(h => `<a href="${h.route}">${esc(h.label)}</a>`).join("") : `<span class="muted">nothing found</span>`;
});
$("search").addEventListener("keydown", async e => {
  if (e.key === "Escape") $("hits").hidden = true;
  if (e.key !== "Enter") return;
  const [first] = await lookup($("search").value).catch(() => []);
  if (first) { location.hash = first.route; $("hits").hidden = true; }
});
document.addEventListener("click", e => {
  if (e.target.id !== "search") $("hits").hidden = true;
});

show();
