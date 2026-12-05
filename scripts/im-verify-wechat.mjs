const BASE = 'https://ilinkai.weixin.qq.com';

function randomUin() {
  const n = (Math.random() * 0xFFFFFFFF >>> 0).toString(10);
  return Buffer.from(n).toString('base64');
}

async function main() {
  console.log('=== WeChat iLink Protocol Verification ===\n');

  // Step 1: Get QR code
  console.log('1. Getting QR code...');
  const qrRes = await fetch(`${BASE}/ilink/bot/get_bot_qrcode?bot_type=3`);
  const qr = await qrRes.json();
  console.log('   QR Token:', qr.qrcode);
  console.log('   Scan this QR code URL in WeChat:');
  console.log('   ' + qr.qrcode_img_content);
  console.log('   (Open the URL in browser to show QR, then scan with WeChat)\n');

  // Step 2: Poll for confirmation
  console.log('2. Waiting for QR scan (polling every 1s)...');
  let creds = null;
  while (!creds) {
    const statusRes = await fetch(`${BASE}/ilink/bot/get_qrcode_status?qrcode=${qr.qrcode}`, {
      headers: { 'iLink-App-ClientVersion': '1' }
    });
    const status = await statusRes.json();
    console.log('   Status:', status.status);
    
    if (status.status === 'confirmed') {
      creds = {
        token: status.bot_token,
        botId: status.ilink_bot_id,
        userId: status.ilink_user_id,
        baseUrl: status.baseurl || BASE
      };
    } else if (status.status === 'expired') {
      console.error('❌ QR code expired. Re-run the script.');
      process.exit(1);
    }
    await new Promise(r => setTimeout(r, 1000));
  }
  console.log('\n3. ✅ Login successful!');
  console.log('   Bot ID:', creds.botId);
  console.log('   User ID:', creds.userId);
  console.log('   Base URL:', creds.baseUrl);

  // Step 3: Long-poll for messages
  console.log('\n4. Long-polling for messages (35s timeout)...');
  const headers = {
    'Content-Type': 'application/json',
    'AuthorizationType': 'ilink_bot_token',
    'Authorization': `Bearer ${creds.token}`,
    'X-WECHAT-UIN': randomUin()
  };
  
  try {
    const updatesRes = await fetch(`${creds.baseUrl}/ilink/bot/getupdates`, {
      method: 'POST',
      headers,
      body: JSON.stringify({
        get_updates_buf: '',
        base_info: { channel_version: 'yeli-verify/1.0' }
      }),
      signal: AbortSignal.timeout(40000)
    });
    const updates = await updatesRes.json();
    console.log('   Response:', JSON.stringify(updates, null, 2));

    if (updates.msgs?.length > 0) {
      const msg = updates.msgs[0];
      console.log('\n5. 📨 Received message from:', msg.from_user_id);
      console.log('   Text:', msg.item_list?.[0]?.text_item?.text);

      // Step 4: Send reply
      console.log('\n6. Sending reply...');
      const sendRes = await fetch(`${creds.baseUrl}/ilink/bot/sendmessage`, {
        method: 'POST',
        headers,
        body: JSON.stringify({
          msg: {
            from_user_id: '',
            to_user_id: msg.from_user_id,
            client_id: `yeli-${Date.now()}`,
            message_type: 2,
            message_state: 2,
            context_token: msg.context_token,
            item_list: [{ type: 1, text_item: { text: '你好！我是夜璃的协议验证程序，消息已收到 ✅' } }]
          },
          base_info: { channel_version: 'yeli-verify/1.0' }
        })
      });
      console.log('   Send result:', await sendRes.json());
    } else {
      console.log('\n5. No messages (normal for first poll - send a message to your bot from WeChat and re-run)');
    }
  } catch (e) {
    if (e.name === 'TimeoutError' || e.name === 'AbortError') {
      console.log('   Long-poll timeout (normal - no messages pending)');
    } else {
      throw e;
    }
  }

  console.log('\n=== Verification complete ===');
}
main().catch(e => { console.error(e); process.exit(1); });
