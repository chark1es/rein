/**
 * Demo mode's dev server page (ADR-158): what a forwarded Vite app looks
 * like, so the demo and its screenshots show the Preview tab doing its job.
 * Only demo mode frames it; a real server's page always comes from the server.
 */
export function demoServerPage(port: number): string {
  return `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Tidewater · Dashboard</title>
<style>
:root{color-scheme:light;font:14px/1.45 ui-sans-serif,system-ui,-apple-system,"Segoe UI",Roboto,Arial,Helvetica,sans-serif;color:#1d2433;background:#f6f7f9}
body{margin:0}
header{display:flex;align-items:center;gap:10px;padding:14px 20px;background:#fff;border-bottom:1px solid #e3e6ec}
.logo{width:22px;height:22px;border-radius:6px;background:linear-gradient(135deg,#0e7c86,#2bb3a3)}
header b{font-size:15px}header span{margin-left:auto;color:#6b7385;font-size:12px}
main{padding:20px;display:grid;gap:14px;grid-template-columns:repeat(auto-fit,minmax(150px,1fr))}
.card{background:#fff;border:1px solid #e3e6ec;border-radius:10px;padding:14px}
.k{color:#6b7385;font-size:12px}.v{font-size:22px;font-weight:600;margin-top:4px}
.wide{grid-column:1/-1}.bar{display:flex;align-items:flex-end;gap:6px;height:90px;margin-top:10px}
.bar i{flex:1;background:#2bb3a3;border-radius:3px 3px 0 0;opacity:.85}
</style></head><body>
<header><div class="logo"></div><b>Tidewater</b><span>dev · localhost:${port}</span></header>
<main>
<div class="card"><div class="k">Active stations</div><div class="v">128</div></div>
<div class="card"><div class="k">Readings today</div><div class="v">41,902</div></div>
<div class="card"><div class="k">Alerts</div><div class="v">3</div></div>
<div class="card wide"><div class="k">High tide, next 7 days (m)</div>
<div class="bar"><i style="height:62%"></i><i style="height:70%"></i><i style="height:81%"></i><i style="height:88%"></i><i style="height:84%"></i><i style="height:73%"></i><i style="height:66%"></i></div></div>
</main></body></html>`;
}
