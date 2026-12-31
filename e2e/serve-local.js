// Serve only the compiled test editor on a free loopback port.
const http = require('node:http');
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const preview = process.argv[2] === '--preview';
const root = preview ? path.join(__dirname,'..','target','editor-preview') :
  path.resolve(process.env.WEB_DIST || path.join(__dirname,'..','dist'));
if (preview && !fs.existsSync(path.join(root,'installers'))) throw new Error('Build the Mac preview first');
const types = {'.js':'text/javascript','.css':'text/css','.wasm':'application/wasm','.html':'text/html','.json':'application/json','.ttf':'font/ttf'};
const server = http.createServer((req,res) => {
  const url = new URL(req.url,'http://127.0.0.1');
  let filename;
  try { filename = path.resolve(root,'.' + decodeURIComponent(url.pathname)); }
  catch { return res.writeHead(400).end(); }
  if (filename.includes('\0')) return res.writeHead(400).end();
  if (preview && !['127.0.0.1:8080','localhost:8080'].includes(req.headers.host)) return res.writeHead(403).end();
  if (preview) res.setHeader('Cache-Control','no-store');
  if (!filename.startsWith(root + path.sep) && filename !== root) return res.writeHead(403).end();
  if (!path.extname(filename) || !fs.existsSync(filename) && !/^\/(vendor|installers)\//.test(url.pathname)) filename = path.join(root,'index.html');
  res.setHeader('Content-Type',types[path.extname(filename)] || 'application/octet-stream');
  fs.createReadStream(filename).on('error',()=>res.writeHead(404).end()).pipe(res);
});
server.listen(preview ? 8080 : 0,'127.0.0.1',async () => {
  if (preview) {
    console.log('Local Ferrocode preview at http://127.0.0.1:8080/');
    return;
  }
  try {
    for (const suite of process.argv.slice(2)) {
      if (!/^[a-z]+$/.test(suite)) throw new Error('Invalid test suite');
      const child = spawn(process.execPath,[suite + '.js'],{cwd:__dirname,stdio:'inherit',
        env:{...process.env,APP_URL:'http://127.0.0.1:' + server.address().port + '/'}});
      const code = await new Promise(resolve => child.on('exit',resolve));
      if (code !== 0) process.exitCode = 1;
    }
  } finally { server.close(); }
});
