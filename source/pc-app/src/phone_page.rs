//! Phone remote: a small web page served by TV Control on port 8080, opened in the phone's browser.
//! Every request must carry the PIN shown in TV Control, so other people on the Wi-Fi cannot use it.

pub const PAGE: &str = r##"<!doctype html>
<html><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no">
<meta name="theme-color" content="#141414">
<title>TV Control</title>
<style>
 *{box-sizing:border-box;-webkit-tap-highlight-color:transparent;user-select:none}
 body{margin:0;background:#141414;color:#e8e8e8;font-family:system-ui,Segoe UI,Roboto,sans-serif}
 header{display:flex;align-items:center;gap:8px;padding:12px 14px 4px}
 header b{font-size:17px} #dot{width:9px;height:9px;border-radius:50%;background:#777}
 #now{padding:0 14px 8px;font-size:13px;color:#8a8a8a}
 #shotwrap{margin:0 10px 8px;background:#000;border-radius:10px;overflow:hidden;display:none}
 #shot{width:100%;display:block}
 .grid{display:grid;grid-template-columns:repeat(3,1fr);gap:8px;padding:0 10px 10px}
 button{background:#2a2a2a;color:#e8e8e8;border:0;border-radius:12px;padding:14px 4px;font-size:14px}
 button:active{background:#e8553a;color:#fff}
 button i{display:block;font-style:normal;font-size:20px;color:#e8553a;margin-bottom:3px}
 button:active i{color:#fff}
 .pad{display:grid;grid-template-columns:repeat(3,1fr);gap:8px;padding:4px 40px 12px}
 .pad button{padding:18px 0;font-size:20px;color:#e8553a}
 .pad .ok{color:#fff;font-size:16px;font-weight:600}
 .wide{grid-column:span 3} .on i{color:#3ecf6e} .off i{color:#d64545}
 h3{margin:6px 14px;font-size:12px;color:#8a8a8a;font-weight:600;letter-spacing:.5px}
 #apps button{font-size:13px;padding:10px 4px}
 #apps img{width:36px;height:36px;display:block;margin:0 auto 5px;border-radius:8px}
 #msg{position:fixed;bottom:12px;left:50%;transform:translateX(-50%);background:#333;padding:8px 14px;
      border-radius:16px;font-size:13px;opacity:0;transition:opacity .3s}
 .dim{opacity:.35;pointer-events:none}
</style></head><body>
<header><span id="dot"></span><b>TV Control</b></header>
<div id="now">Connecting…</div>
<div id="shotwrap"><img id="shot" alt=""></div>
<div id="ctl">
<div class="grid">
 <button onclick="k('HOME')"><i>⌂</i>Home</button>
 <button onclick="k('BACK')"><i>↩</i>Back</button>
 <button onclick="k('MENU')"><i>☰</i>Menu</button>
</div>
<div class="pad">
 <span></span><button onclick="k('UP')">▲</button><span></span>
 <button onclick="k('LEFT')">◀</button><button class="ok" onclick="k('OK')">OK</button><button onclick="k('RIGHT')">▶</button>
 <span></span><button onclick="k('DOWN')">▼</button><span></span>
</div>
<div class="grid">
 <button onclick="k('VOL_UP')"><i>🔊</i>Vol +</button>
 <button onclick="k('MUTE')"><i>🔇</i>Mute</button>
 <button onclick="k('CH_UP')"><i>⌃</i>CH +</button>
 <button onclick="k('VOL_DOWN')"><i>🔉</i>Vol −</button>
 <button onclick="k('TV')"><i>📺</i>Live TV</button>
 <button onclick="k('CH_DOWN')"><i>⌄</i>CH −</button>
</div>
<h3>NUMBERS</h3>
<div class="grid">
 <button onclick="k('1')">1</button><button onclick="k('2')">2</button><button onclick="k('3')">3</button>
 <button onclick="k('4')">4</button><button onclick="k('5')">5</button><button onclick="k('6')">6</button>
 <button onclick="k('7')">7</button><button onclick="k('8')">8</button><button onclick="k('9')">9</button>
 <button onclick="k('LAST_CH')">Last</button><button onclick="k('0')">0</button><button onclick="k('INFO')">Info</button>
</div>
<h3>APPS</h3>
<div class="grid" id="apps"></div>
</div>
<h3>TV</h3>
<div class="grid">
 <button id="live" onclick="live()"><i>👁</i>Live view</button>
 <button id="scr" onclick="post('/screen')"><i>◐</i>Screen</button>
 <button id="pwr" onclick="power()"><i>⏻</i>TV</button>
</div>
<div id="msg"></div>
<script>
const KEY=new URLSearchParams(location.search).get('k')||localStorage.getItem('tvk')||'';
localStorage.setItem('tvk',KEY);
let st={}, liveOn=false;
function toast(t){const m=document.getElementById('msg');m.textContent=t;m.style.opacity=1;clearTimeout(m._t);m._t=setTimeout(()=>m.style.opacity=0,1500)}
function post(u){return fetch(u+(u.includes('?')?'&':'?')+'k='+KEY,{method:'POST'}).then(r=>{if(r.status==403)toast('Wrong PIN - open the link shown in TV Control');return r})}
function k(n){if(navigator.vibrate)navigator.vibrate(15);post('/key/'+n)}
function power(){if(!st.online){toast('TV is off - use its remote to turn it on');return}
 if(confirm('Turn the TV off? You will need the remote to turn it on.'))post('/power')}
function live(){liveOn=!liveOn;document.getElementById('shotwrap').style.display=liveOn?'block':'none';
 document.getElementById('live').classList.toggle('on',liveOn);if(liveOn)shot()}
function shot(){if(!liveOn)return;const i=document.getElementById('shot');const n=new Image();
 n.onload=()=>{i.src=n.src;setTimeout(shot,300)};n.onerror=()=>setTimeout(shot,2000);
 n.src='/shot.jpg?k='+KEY+'&t='+Date.now()}
async function state(){try{const r=await fetch('/state?k='+KEY);if(r.status==403){document.getElementById('now').textContent='Wrong PIN - open the link shown in TV Control';return}
 st=await r.json();
 document.getElementById('dot').style.background=st.online?'#3ecf6e':'#d64545';
 document.getElementById('now').textContent=st.online?(st.now||'On')+(st.screen_off?'  ·  screen off, muted':''):'TV is off';
 document.getElementById('ctl').classList.toggle('dim',!st.online);
 const s=document.getElementById('scr');s.className=st.screen_off?'off':'on';s.lastChild.textContent=st.screen_off?'Screen: Off':'Screen: On';
 const p=document.getElementById('pwr');p.className=st.online?'on':'off';p.lastChild.textContent=st.online?'TV: On':'TV: Off';
 const a=document.getElementById('apps');if(!a.children.length&&st.apps)st.apps.forEach((n,i)=>{const b=document.createElement('button');const im=document.createElement('img');im.src='/icon/'+i+'?k='+KEY;im.onerror=()=>im.remove();b.appendChild(im);b.appendChild(document.createTextNode(n));b.onclick=()=>{post('/app/'+i);toast('Opening '+n)};a.appendChild(b)});
}catch(e){document.getElementById('dot').style.background='#777';document.getElementById('now').textContent='Laptop not reachable'}}
state();setInterval(state,2000);
</script></body></html>"##;
