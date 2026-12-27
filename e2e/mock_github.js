// A small in-memory stand-in for the parts of the GitHub REST API ferrocode
// uses, so the commit pipeline can be exercised end to end without a real
// repository or token. Blob SHAs are real git SHAs; fast-forward rules on
// ref updates are enforced the way GitHub enforces them.

const http = require('http');
const crypto = require('crypto');

const PORT = Number(process.env.MOCK_PORT || 8090);
const sha1 = (data) => crypto.createHash('sha1').update(data).digest('hex');
const blobSha = (buf) => sha1(Buffer.concat([Buffer.from(`blob ${buf.length}\0`), buf]));

const blobs = new Map(); // sha -> Buffer
const trees = new Map(); // sha -> Map(path -> {mode, sha})
const commits = new Map(); // sha -> {sha, tree, parents, message}
const refs = new Map(); // branch -> commit sha
const requests = []; // "METHOD path"

function putBlob(content) {
  const buf = Buffer.isBuffer(content) ? content : Buffer.from(content, 'utf8');
  const sha = blobSha(buf);
  blobs.set(sha, buf);
  return sha;
}

function putTree(files) {
  const listing = [...files.entries()].sort().map(([p, e]) => `${e.mode} ${p} ${e.sha}`).join('\n');
  const sha = sha1(`tree\n${listing}`);
  trees.set(sha, files);
  return sha;
}

function putCommit(tree, parents, message) {
  const sha = sha1(`commit ${tree} ${parents.join(',')} ${message} ${commits.size}`);
  commits.set(sha, { sha, tree, parents, message });
  return sha;
}

function isAncestor(ancestor, descendant) {
  const stack = [descendant];
  while (stack.length) {
    const sha = stack.pop();
    if (sha === ancestor) return true;
    const commit = commits.get(sha);
    if (commit) stack.push(...commit.parents);
  }
  return false;
}

// Seed repository: demo/site, branch main.
{
  const files = new Map();
  const add = (path, content, mode = '100644') => files.set(path, { mode, sha: putBlob(content) });
  add('README.md', '# Demo site\n\nA small repository for testing.\n');
  add('LICENSE', 'MIT License\n');
  add('src/main.rs', 'fn main() {\n    println!("hello");\n}\n');
  add('src/lib.rs', 'pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n');
  add('src/ui/mod.rs', '// ui\n');
  add('scripts/build.sh', '#!/bin/sh\ncargo build\n', '100755');
  add('assets/logo.png', Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x00, 0x01, 0x02, 0xff]));
  refs.set('main', putCommit(putTree(files), [], 'Initial commit'));
}

// Seed repository: demo/other, branch trunk — a second repository, so tests
// can switch between two of them through the address bar.
{
  const files = new Map();
  const add = (path, content, mode = '100644') => files.set(path, { mode, sha: putBlob(content) });
  add('README.md', '# The other repository\n');
  add('main.py', 'print("hello from the other side")\n');
  refs.set('trunk', putCommit(putTree(files), [], 'Initial commit'));
}

function listTree(sha) {
  const files = trees.get(sha);
  const out = [];
  const dirs = new Set();
  for (const [path, entry] of files) {
    const parts = path.split('/');
    for (let i = 1; i < parts.length; i++) dirs.add(parts.slice(0, i).join('/'));
    out.push({ path, mode: entry.mode, type: 'blob', sha: entry.sha, size: blobs.get(entry.sha).length });
  }
  for (const dir of dirs) out.push({ path: dir, mode: '040000', type: 'tree', sha: sha1(`dir ${dir} ${sha}`) });
  out.sort((a, b) => a.path.localeCompare(b.path));
  return { sha, tree: out, truncated: false };
}

const commitJson = (c) => ({
  sha: c.sha,
  tree: { sha: c.tree },
  message: c.message,
  parents: c.parents.map((sha) => ({ sha })),
  html_url: `http://127.0.0.1:${PORT}/demo/site/commit/${c.sha}`,
});

let rateRemaining = 5000;

const server = http.createServer((req, res) => {
  const chunks = [];
  req.on('data', (c) => chunks.push(c));
  req.on('end', () => {
    const url = new URL(req.url, `http://127.0.0.1:${PORT}`);
    const path = decodeURIComponent(url.pathname);
    const cors = {
      'Access-Control-Allow-Origin': '*',
      'Access-Control-Allow-Headers': 'authorization, content-type, accept, x-github-api-version',
      'Access-Control-Allow-Methods': 'GET, POST, PATCH, OPTIONS',
      'Access-Control-Expose-Headers': 'x-ratelimit-remaining, x-ratelimit-limit, x-github-request-id',
    };
    if (req.method === 'OPTIONS') {
      res.writeHead(204, cors);
      return res.end();
    }
    const send = (status, body, raw) => {
      rateRemaining -= 1;
      res.writeHead(status, {
        ...cors,
        'Content-Type': raw ? 'application/octet-stream' : 'application/json',
        'x-ratelimit-remaining': String(rateRemaining),
        'x-ratelimit-limit': '5000',
        'x-github-request-id': `MOCK:${requests.length}`,
      });
      res.end(raw ? body : JSON.stringify(body));
    };
    const body = chunks.length ? JSON.parse(Buffer.concat(chunks).toString('utf8') || 'null') : null;

    // ---- test controls (not part of the GitHub API) ----
    if (path === '/__test/state') {
      const heads = Object.fromEntries(refs);
      const files = {};
      for (const [branch, sha] of refs) {
        files[branch] = {};
        for (const [p, e] of trees.get(commits.get(sha).tree)) {
          const buf = blobs.get(e.sha);
          files[branch][p] = { mode: e.mode, text: buf.includes(0) ? '<binary>' : buf.toString('utf8') };
        }
      }
      return send(200, { heads, files, commits: [...commits.values()], requests });
    }
    if (path === '/__test/push' && req.method === 'POST') {
      // Someone else pushes a commit to a branch.
      const head = refs.get(body.branch || 'main');
      const files = new Map(trees.get(commits.get(head).tree));
      if (body.content === null) files.delete(body.path);
      else files.set(body.path, { mode: '100644', sha: putBlob(body.content) });
      const sha = putCommit(putTree(files), [head], body.message || 'External change');
      refs.set(body.branch || 'main', sha);
      return send(200, { sha });
    }

    requests.push(`${req.method} ${path}${url.search}`);
    const authed = (req.headers.authorization || '').startsWith('Bearer ');

    if (path === '/user') return authed ? send(200, { login: 'tester' }) : send(401, { message: 'Requires authentication' });

    const repo = path.match(/^\/repos\/(demo\/site|demo\/other)/);
    if (!repo) return send(404, { message: 'Not Found' });
    const rest = path.slice(repo[0].length);

    if (rest === '' && req.method === 'GET') {
      return send(200, {
        full_name: repo[1],
        default_branch: repo[1] === 'demo/other' ? 'trunk' : 'main',
        private: false,
        html_url: `http://127.0.0.1:${PORT}/${repo[1]}`,
        ...(authed ? { permissions: { push: true, pull: true } } : {}),
      });
    }
    let m;
    if ((m = rest.match(/^\/git\/ref\/heads\/(.+)$/)) && req.method === 'GET') {
      const sha = refs.get(m[1]);
      return sha ? send(200, { ref: `refs/heads/${m[1]}`, object: { sha, type: 'commit' } }) : send(404, { message: 'Not Found' });
    }
    if ((m = rest.match(/^\/git\/commits\/([0-9a-f]+)$/)) && req.method === 'GET') {
      const c = commits.get(m[1]);
      return c ? send(200, commitJson(c)) : send(404, { message: 'Not Found' });
    }
    if ((m = rest.match(/^\/git\/trees\/([0-9a-f]+)$/)) && req.method === 'GET') {
      return trees.has(m[1]) ? send(200, listTree(m[1])) : send(404, { message: 'Not Found' });
    }
    if ((m = rest.match(/^\/git\/blobs\/([0-9a-f]+)$/)) && req.method === 'GET') {
      const buf = blobs.get(m[1]);
      if (!buf) return send(404, { message: 'Not Found' });
      if ((req.headers.accept || '').includes('raw')) return send(200, buf, true);
      return send(200, { sha: m[1], encoding: 'base64', content: buf.toString('base64') });
    }
    if (!authed && req.method !== 'GET') return send(401, { message: 'Requires authentication' });

    if (rest === '/git/blobs' && req.method === 'POST') {
      const buf = body.encoding === 'base64' ? Buffer.from(body.content, 'base64') : Buffer.from(body.content, 'utf8');
      return send(201, { sha: putBlob(buf) });
    }
    if (rest === '/git/trees' && req.method === 'POST') {
      const base = trees.get(body.base_tree);
      if (!base) return send(422, { message: 'base_tree not found' });
      const files = new Map(base);
      for (const entry of body.tree) {
        if (entry.sha === null) files.delete(entry.path);
        else if (!blobs.has(entry.sha)) return send(422, { message: `tree.sha ${entry.sha} is not a valid blob` });
        else files.set(entry.path, { mode: entry.mode, sha: entry.sha });
      }
      return send(201, { sha: putTree(files) });
    }
    if (rest === '/git/commits' && req.method === 'POST') {
      if (!trees.has(body.tree)) return send(422, { message: 'Tree SHA does not exist' });
      const sha = putCommit(body.tree, body.parents, body.message);
      return send(201, commitJson(commits.get(sha)));
    }
    if ((m = rest.match(/^\/git\/refs\/heads\/(.+)$/)) && req.method === 'PATCH') {
      const current = refs.get(m[1]);
      if (!current) return send(422, { message: 'Reference does not exist' });
      if (!body.force && !isAncestor(current, body.sha)) return send(422, { message: 'Update is not a fast forward' });
      refs.set(m[1], body.sha);
      return send(200, { ref: `refs/heads/${m[1]}`, object: { sha: body.sha } });
    }
    if (rest === '/git/refs' && req.method === 'POST') {
      const name = body.ref.replace(/^refs\/heads\//, '');
      if (refs.has(name)) return send(422, { message: 'Reference already exists' });
      refs.set(name, body.sha);
      return send(201, { ref: body.ref, object: { sha: body.sha } });
    }
    return send(404, { message: 'Not Found' });
  });
});

server.listen(PORT, '127.0.0.1', () => console.log(`mock GitHub API on http://127.0.0.1:${PORT}`));
