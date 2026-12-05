import WebSocket from 'ws';
import { readFileSync, existsSync } from 'fs';
import { createInterface } from 'readline';

const rl = createInterface({ input: process.stdin, output: process.stdout });
const ask = (q) => new Promise(r => rl.question(q, r));

const APP_ID = process.env.QQ_APP_ID || await ask('QQ_APP_ID: ');
const APP_SECRET = process.env.QQ_APP_SECRET || await ask('QQ_APP_SECRET: ');

async function getToken() {
  const res = await fetch('https://bots.qq.com/app/getAppAccessToken', {
    method: 'POST',
    body: JSON.stringify({ appId: APP_ID, clientSecret: APP_SECRET }),
    headers: { 'Content-Type': 'application/json' }
  });
  const data = await res.json();
  if (!data.access_token) throw new Error('Failed to get token: ' + JSON.stringify(data));
  return data.access_token;
}

async function getGateway(token) {
  const res = await fetch('https://api.sgroup.qq.com/gateway/bot', {
    headers: { 'Authorization': `QQBot ${token}` }
  });
  return (await res.json()).url;
}

async function main() {
  const token = await getToken();
  const gatewayUrl = await getGateway(token);
  console.log('Gateway URL:', gatewayUrl);

  const ws = new WebSocket(gatewayUrl);
  let sessionId = null;
  let seq = 0;
  let heartbeatInterval = null;

  ws.on('message', (raw) => {
    const msg = JSON.parse(raw.toString());
    console.log('←', JSON.stringify(msg, null, 2));

    if (msg.op === 10) {
      const interval = msg.d.heartbeat_interval;
      ws.send(JSON.stringify({
        op: 2,
        d: {
          token: `QQBot ${token}`,
          intents: 513,
          shard: [0, 1],
          properties: { $os: 'windows', $browser: 'yeli-verify', $device: 'yeli-verify' }
        }
      }));
      heartbeatInterval = setInterval(() => {
        ws.send(JSON.stringify({ op: 1, d: seq || null }));
      }, interval);
    } else if (msg.op === 0) {
      seq = msg.s || seq;
      if (msg.t === 'READY') sessionId = msg.d.session_id;
    } else if (msg.op === 11) {
      // Heartbeat ACK
    }
  });

  ws.on('open', () => console.log('✅ WebSocket connected'));
  ws.on('close', () => { clearInterval(heartbeatInterval); console.log('❌ Closed'); rl.close(); });
  ws.on('error', (e) => console.error('⚠️ Error:', e.message));

  await new Promise(r => setTimeout(r, 10000));
  ws.close();
  console.log('Session ID:', sessionId);
  console.log('Seq:', seq);
}
main().catch(e => { console.error(e); process.exit(1); });
