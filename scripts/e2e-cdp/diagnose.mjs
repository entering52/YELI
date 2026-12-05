/**
 * 诊断：为什么主窗口停在 about:blank
 * 逐层排除：① Tauri 是否发起导航 ② 导航是否可达 ③ 前端是否报错
 */
import { App } from './harness.mjs'
import { screenshot } from './cdp.mjs'
import { join } from 'node:path'

const ROOT = new URL('../../', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1')
const OUT = join(ROOT, 'tests/e2e-cdp/artifacts/diagnose')
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const app = new App({ log: (l) => console.log(l) })
try {
  await app.start({ reload: false, waitForMount: false })
  const cdp = app.cdp

  console.log(`\n--- A. 当前文档 ---`)
  console.log(
    JSON.stringify(
      await cdp.eval(`({ url: location.href, readyState: document.readyState, html: document.documentElement.outerHTML.length })`)
    )
  )

  console.log(`\n--- B. 导航历史（Tauri 发起过导航吗）---`)
  const hist = await cdp.send('Page.getNavigationHistory').catch((e) => ({ error: e.message }))
  console.log(JSON.stringify(hist, null, 2))

  console.log(`\n--- C. 手动导航到 devUrl ---`)
  const netEvents = []
  cdp.on('Network.requestWillBeSent', (p) => netEvents.push({ type: 'req', url: p.request.url }))
  cdp.on('Network.loadingFailed', (p) => netEvents.push({ type: 'fail', id: p.requestId, err: p.errorText, blocked: p.blockedReason }))
  cdp.on('Network.responseReceived', (p) => netEvents.push({ type: 'res', url: p.response.url, status: p.response.status }))
  await cdp.send('Network.enable')

  const nav = await cdp.send('Page.navigate', { url: 'http://localhost:1420/' }).catch((e) => ({ error: e.message }))
  console.log(`navigate 结果: ${JSON.stringify(nav)}`)
  await sleep(5000)

  console.log(`\n--- D. 导航后文档 ---`)
  console.log(
    JSON.stringify(
      await cdp.eval(`({
        url: location.href,
        title: document.title,
        readyState: document.readyState,
        htmlLen: document.documentElement.outerHTML.length,
        bodyLen: document.body.innerText.length,
        appHtmlLen: document.querySelector('#app')?.innerHTML.length ?? -1,
        bodyHead: document.body.innerText.replace(/\\s+/g,' ').slice(0,200)
      })`)
    )
  )

  console.log(`\n--- E. 网络事件 (${netEvents.length}) ---`)
  netEvents.slice(0, 25).forEach((e) => console.log(`  ${JSON.stringify(e)}`))

  console.log(`\n--- F. 前端 console / 异常 ---`)
  app.console.slice(0, 20).forEach((c) => console.log(`  [${c.level}] ${c.text.slice(0, 200)}`))
  app.errors.slice(0, 10).forEach((e) => console.log(`  [err] ${e.text?.slice(0, 300)}`))

  await screenshot(cdp, join(OUT, 'after-navigate.png'))
  console.log(`\n截图: ${join(OUT, 'after-navigate.png')}`)
} catch (e) {
  console.error(`\n[FAILED] ${e.message}`)
  process.exitCode = 1
} finally {
  await app.stop()
}
