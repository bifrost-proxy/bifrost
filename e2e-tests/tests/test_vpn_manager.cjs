// Real manager + browser. All connection attempts use a closed loopback
// gateway and must fail before the adapter or host routes are touched.
const {chromium}=require('../../web/node_modules/@playwright/test')
const {spawn}=require('node:child_process')
const assert=require('node:assert/strict')
const {once}=require('node:events')
const fs=require('node:fs'),path=require('node:path')
const root=fs.mkdtempSync(path.resolve('.bifrost-e2e-manager-'))
const child=spawn(path.resolve(process.env.BIFROST_BIN||'target/debug/bifrost'),['vpn','manage'],{env:{...process.env,BIFROST_DATA_DIR:root,BIFROST_DISABLE_TRAY:'1'}})
const config={outbounds:[{type:'trojan',server:'127.0.0.1',server_port:1,password:'test-only',tag:'gateway',tls:{enabled:true,server_name:'localhost'}}]}
async function main(){
let browser
try{
const [data]=await once(child.stdout,'data')
const url=data.toString().trim()
assert.match(url,/^http:\/\/127\.0\.0\.1:\d+\/#/)
browser=await chromium.launch()
const page=await browser.newPage()
page.setDefaultTimeout(8000)
const errors=[]
page.on('pageerror',e=>errors.push(e.message))
await page.goto(url)
const $=s=>page.locator('#'+s)
await page.waitForFunction(()=>document.querySelector('#badge').textContent==='未连接')
assert.equal((await page.request.post(new URL('/state',url).href)).status(),403)
const upload=async (name,c)=>{
await $('file').setInputFiles({name:name+'.json',mimeType:'application/json',buffer:Buffer.from(JSON.stringify(c))})
await $('import').click()
}
await upload('unsafe',{...config,script:'unsupported'})
await $('error').waitFor({state:'visible'})
await upload('studio',config)
await page.waitForFunction(()=>document.querySelector('#profile').value==='studio')
await $('mode').selectOption('smart')
await $('direct').fill('192.0.2.0/24')
await $('save').click()
await page.waitForFunction(()=>document.querySelector('#notice').textContent==='设置已保存')
await page.reload()
await page.waitForFunction(()=>document.querySelector('#direct').value==='192.0.2.0/24')
assert.equal(await $('mode').inputValue(),'smart')
assert(!((await page.content()).includes('test-only')))
for(const theme of ['light','dark']){
await page.emulateMedia({colorScheme:theme})
await page.setViewportSize({width:theme==='dark'?390:1170,height:860})
assert(await page.evaluate(()=>document.body.scrollWidth<=innerWidth))
}
await $('connect').click()
await $('failure').waitFor({state:'visible'})
await $('remove').waitFor({state:'visible'})
page.once('dialog',d=>d.accept())
await $('remove').click()
await page.waitForFunction(()=>document.querySelector('#profile').options.length===0)
assert.equal(fs.existsSync(path.join(root,'vpn','profile-studio.bpf')),false)
assert.deepEqual(errors,[])
console.log('PASS manager auth, unsupported input, upload, routing, persistent save, light/dark layouts, gateway failure, removal')
}finally{
await browser?.close()
if(child.exitCode===null){child.kill('SIGINT');await once(child,'exit')}
fs.rmSync(root,{recursive:true,force:true})
}
}
main().catch(e=>{console.error(e.message.replace(/#[a-f0-9-]{36}/g,'#...'));process.exitCode=1})
