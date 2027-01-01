// A stand-in for the GitHub API that is backed by a real git repository.
//
// Unlike mock_github.js (which keeps a pretend repository in memory), every
// object here is a real git object in a bare repository on disk. That lets
// the helper's own `git` fetch from and push to the very repository the
// editor commits to through this API, so the two can be tested together.
//
//   GIT_REPO=/path/to/site.git PORT=8091 node git_github.js
//
// Serves the repository as demo/site with the endpoints ferrocode uses, and
// as a git remote at /demo/site.git. With GIT_TOKEN set the remote behaves
// like a private repository on GitHub: git gets "401" unless it presents
// that token as the password of `x-access-token`.

const http = require('http');
const { execFileSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

const PORT = Number(process.env.PORT || 8091);
const REPO = process.env.GIT_REPO && path.resolve(process.env.GIT_REPO);
const TOKEN = process.env.GIT_TOKEN || '';
if (!REPO) throw new Error('set GIT_REPO to a bare repository');

// What git did over HTTP, for the tests to look at.
const gitRequests = { refused: 0, served: 0, pushes: 0 };

// Releases, as far as publishing a build needs them. Kept in memory.
const releases = [];
const releaseCalls = { uploads: 0, deleted: 0, refused: 0 };
let nextId = 1;
const HERE = () => `http://127.0.0.1:${PORT}`;
const assetJson = (release, asset) => ({
  id: asset.id,
  name: asset.name,
  size: asset.bytes.length,
  browser_download_url: `${HERE()}/demo/site/releases/download/${release.tag_name}/${encodeURIComponent(asset.name)}`,
});
const releaseJson = (release) => ({
  id: release.id,
  tag_name: release.tag_name,
  target_commitish: release.target_commitish,
  name: release.name,
  body: release.body,
  prerelease: release.prerelease,
  html_url: `${HERE()}/demo/site/releases/tag/${release.tag_name}`,
  // As GitHub does, uploads go to another address, given as a template.
  upload_url: `${HERE()}/uploads/repos/demo/site/releases/${release.id}/assets{?name,label}`,
  assets: release.assets.map((asset) => assetJson(release, asset)),
});

const ENV = {
  ...process.env,
  GIT_DIR: '.',
  GIT_CONFIG_GLOBAL: process.env.FERROCODE_TEST_GIT_CONFIG || (process.platform === 'win32' ? 'NUL' : '/dev/null'),
  GIT_CONFIG_NOSYSTEM: '1',
  GIT_AUTHOR_NAME: 'Test User',
  GIT_AUTHOR_EMAIL: '4242+tester@users.noreply.github.com',
  GIT_COMMITTER_NAME: 'GitHub',
  GIT_COMMITTER_EMAIL: 'noreply@github.com',
};

function git(args, options = {}) {
  return execFileSync('git', args, {
    cwd: REPO,
    env: { ...ENV, ...(options.env || {}) },
    input: options.input,
    maxBuffer: 256 * 1024 * 1024,
    encoding: options.raw ? 'buffer' : 'utf8',
    stdio: ['pipe', 'pipe', 'pipe'],
  });
}

const sha = (text) => text.trim();
const isSha = (text) => /^[0-9a-f]{40}$/.test(text);

function send(res, status, body, extra = {}) {
  const raw = Buffer.isBuffer(body);
  res.writeHead(status, {
    'Content-Type': raw ? 'application/octet-stream' : 'application/json',
    'Access-Control-Allow-Origin': '*',
    'Access-Control-Allow-Headers': 'authorization, content-type, accept, x-github-api-version',
    'Access-Control-Allow-Methods': 'GET, POST, PATCH, DELETE, OPTIONS',
    'Access-Control-Expose-Headers': 'x-ratelimit-remaining, x-ratelimit-limit, x-github-request-id',
    'x-ratelimit-limit': '5000',
    'x-ratelimit-remaining': '4999',
    ...extra,
  });
  res.end(raw ? body : JSON.stringify(body));
}

function commitJson(id) {
  const [tree, ...parents] = git(['log', '-1', '--format=%T %P', id, '--']).trim().split(/\s+/);
  return {
    sha: id,
    tree: { sha: tree },
    parents: parents.filter(Boolean).map((parent) => ({ sha: parent })),
    html_url: `http://127.0.0.1:${PORT}/demo/site/commit/${id}`,
  };
}

// The repository as a git remote: git's own server program does the work.
function serveGit(req, res, body, url) {
  if (TOKEN) {
    const expected = `Basic ${Buffer.from(`x-access-token:${TOKEN}`).toString('base64')}`;
    if (req.headers.authorization !== expected) {
      gitRequests.refused += 1;
      res.writeHead(401, { 'WWW-Authenticate': 'Basic realm="git"' });
      return res.end('authentication required\n');
    }
  }
  gitRequests.served += 1;
  if (url.pathname.endsWith('/git-receive-pack')) gitRequests.pushes += 1;
  const env = {
    ...ENV,
    // Run beside the bare fixture. Keep drive letters and backslashes
    // out of Git's CGI path and never run inside the source checkout.
    GIT_PROJECT_ROOT: '.',
    GIT_HTTP_EXPORT_ALL: '1',
    PATH_INFO: `/${path.basename(REPO)}${url.pathname.slice('/demo/site.git'.length)}`,
    REQUEST_METHOD: req.method,
    QUERY_STRING: url.search.slice(1),
    CONTENT_TYPE: req.headers['content-type'] || '',
    CONTENT_LENGTH: String(body.length),
    // Pushing is only allowed to someone who has signed in.
    REMOTE_USER: 'tester',
    REMOTE_ADDR: '127.0.0.1',
    ...(req.headers['content-encoding'] ? { HTTP_CONTENT_ENCODING: req.headers['content-encoding'] } : {}),
    ...(req.headers['git-protocol'] ? { GIT_PROTOCOL: req.headers['git-protocol'] } : {}),
  };
  delete env.GIT_DIR;
  const output = execFileSync('git', ['http-backend'], {
    cwd: path.dirname(REPO), env, input: body, maxBuffer: 1024 * 1024 * 1024,
  });
  // CGI: headers, a blank line, then the body.
  let split = output.indexOf('\r\n\r\n');
  let gap = 4;
  if (split < 0) {
    split = output.indexOf('\n\n');
    gap = 2;
  }
  if (split < 0) throw new Error('Git HTTP backend did not emit CGI headers');
  const headers = {};
  let status = 200;
  for (const line of output.slice(0, split).toString('latin1').split(/\r?\n/)) {
    const colon = line.indexOf(':');
    if (colon < 0) continue;
    const name = line.slice(0, colon).trim();
    const value = line.slice(colon + 1).trim();
    if (name.toLowerCase() === 'status') status = parseInt(value, 10);
    else headers[name] = value;
  }
  gitRequests.lastStatus = status;
  res.writeHead(status, headers);
  res.end(output.slice(split + gap));
}

function handle(req, res, body) {
  const url = new URL(req.url, `http://127.0.0.1:${PORT}`);
  // Two repository names backed by the same fixture, with distinct
  // mount paths and git URLs for the live repository switch test.
  const split = /^\/(?:repos\/)?demo\/splitproxy(?:\.git)?(?:\/|$)/.test(url.pathname);
  if (split) url.pathname = url.pathname.replace('/demo/splitproxy', '/demo/site');
  if (url.pathname.startsWith('/demo/site.git/')) return serveGit(req, res, body, url);
  if (url.pathname === '/__test/git') return send(res, 200, gitRequests);
  if (url.pathname === '/__test/releases') {
    return send(res, 200, {
      ...releaseCalls,
      releases: releases.map((release) => ({ ...releaseJson(release), assets: release.assets.map((a) => ({ name: a.name, size: a.bytes.length })) })),
    });
  }
  const authed = Boolean(req.headers.authorization);
  const route = `${req.method} ${url.pathname}`;
  const repo = '/repos/demo/site';
  let match;

  // ---- releases ----
  if ((match = /^GET \/demo\/site\/releases\/download\/([^/]+)\/([^/]+)$/.exec(route))) {
    const release = releases.find((r) => r.tag_name === decodeURIComponent(match[1]));
    const asset = release && release.assets.find((a) => a.name === decodeURIComponent(match[2]));
    return asset ? send(res, 200, asset.bytes) : send(res, 404, { message: 'Not Found' });
  }
  if (/\/releases(\/|$)/.test(url.pathname)) {
    // Only with the token itself, as a private repository would have it.
    if (TOKEN && req.headers.authorization !== `Bearer ${TOKEN}`) {
      releaseCalls.refused += 1;
      return send(res, authed ? 403 : 401, { message: 'Bad credentials' });
    }
    if ((match = /^GET \/repos\/demo\/site\/releases\/tags\/(.+)$/.exec(route))) {
      const release = releases.find((r) => r.tag_name === decodeURIComponent(match[1]));
      return release ? send(res, 200, releaseJson(release)) : send(res, 404, { message: 'Not Found' });
    }
    if (route === `POST ${repo}/releases`) {
      const wanted = JSON.parse(body.toString('utf8'));
      try {
        git(['cat-file', '-e', `${wanted.target_commitish}^{commit}`]);
      } catch (_) {
        return send(res, 422, { message: 'Validation Failed: target_commitish is invalid' });
      }
      if (releases.some((r) => r.tag_name === wanted.tag_name)) return send(res, 422, { message: 'Validation Failed: already_exists' });
      const release = { id: nextId++, assets: [], prerelease: false, ...wanted };
      releases.push(release);
      return send(res, 201, releaseJson(release));
    }
    if ((match = /^DELETE \/repos\/demo\/site\/releases\/assets\/(\d+)$/.exec(route))) {
      for (const release of releases) {
        const at = release.assets.findIndex((a) => a.id === Number(match[1]));
        if (at >= 0) {
          release.assets.splice(at, 1);
          releaseCalls.deleted += 1;
          res.writeHead(204);
          return res.end();
        }
      }
      return send(res, 404, { message: 'Not Found' });
    }
    if ((match = /^POST \/uploads\/repos\/demo\/site\/releases\/(\d+)\/assets$/.exec(route))) {
      const release = releases.find((r) => r.id === Number(match[1]));
      const name = url.searchParams.get('name');
      if (!release || !name) return send(res, 404, { message: 'Not Found' });
      if (release.assets.some((a) => a.name === name)) return send(res, 422, { message: 'Validation Failed: already_exists' });
      const asset = { id: nextId++, name, bytes: body };
      release.assets.push(asset);
      releaseCalls.uploads += 1;
      return send(res, 201, assetJson(release, asset));
    }
    return send(res, 404, { message: `Not Found: ${route}` });
  }

  if (route === 'GET /user') {
    if (!authed) return send(res, 401, { message: 'Requires authentication' });
    return send(res, 200, { login: 'tester', id: 4242, name: 'Test User', email: null });
  }
  if (route === `GET ${repo}`) {
    return send(res, 200, {
      full_name: split ? 'demo/splitproxy' : 'demo/site',
      default_branch: 'main',
      private: false,
      // The editor derives the git address from this: <html_url>.git
      html_url: `http://127.0.0.1:${PORT}/demo/${split ? 'splitproxy' : 'site'}`,
      ...(authed ? { permissions: { push: true, pull: true } } : {}),
    });
  }
  if ((match = /^GET \/repos\/demo\/site\/git\/ref\/heads\/(.+)$/.exec(route))) {
    const name = decodeURIComponent(match[1]);
    try {
      const id = sha(git(['rev-parse', '--verify', '--quiet', `refs/heads/${name}`]));
      return send(res, 200, { ref: `refs/heads/${name}`, object: { sha: id, type: 'commit' } });
    } catch (_) {
      return send(res, 404, { message: 'Not Found' });
    }
  }
  if ((match = /^GET \/repos\/demo\/site\/git\/commits\/([0-9a-f]{40})$/.exec(route))) {
    try {
      return send(res, 200, commitJson(match[1]));
    } catch (_) {
      return send(res, 404, { message: 'Not Found' });
    }
  }
  if ((match = /^GET \/repos\/demo\/site\/git\/trees\/([0-9a-f]{40})$/.exec(route))) {
    const listing = git(['ls-tree', '-r', '-t', '-l', '-z', match[1]]);
    const tree = listing
      .split('\0')
      .filter(Boolean)
      .map((line) => {
        const [meta, file] = line.split('\t');
        const [mode, type, id, size] = meta.split(/\s+/);
        return { path: file, mode, type, sha: id, ...(type === 'blob' ? { size: Number(size) } : {}) };
      });
    return send(res, 200, { sha: match[1], tree, truncated: false });
  }
  if ((match = /^GET \/repos\/demo\/site\/git\/blobs\/([0-9a-f]{40})$/.exec(route))) {
    try {
      return send(res, 200, git(['cat-file', 'blob', match[1]], { raw: true }), {
        'Cache-Control': 'public, max-age=31536000, immutable',
      });
    } catch (_) {
      return send(res, 404, { message: 'Not Found' });
    }
  }

  // Everything below writes, which needs a token.
  if (!authed) return send(res, 401, { message: 'Requires authentication' });
  const json = body.length ? JSON.parse(body.toString('utf8')) : {};

  if (route === `POST ${repo}/git/blobs`) {
    const content = json.encoding === 'base64' ? Buffer.from(json.content, 'base64') : Buffer.from(json.content, 'utf8');
    return send(res, 201, { sha: sha(git(['hash-object', '-w', '--stdin'], { input: content })) });
  }
  if (route === `POST ${repo}/git/trees`) {
    const index = path.join(os.tmpdir(), `git-github-index-${process.pid}-${Date.now()}`);
    const env = { GIT_INDEX_FILE: index };
    try {
      if (json.base_tree) git(['read-tree', json.base_tree], { env });
      for (const entry of json.tree) {
        if (entry.sha === null) {
          git(['update-index', '--force-remove', '--', entry.path], { env });
        } else {
          if (!isSha(entry.sha)) return send(res, 422, { message: 'Invalid tree entry' });
          git(['update-index', '--add', '--cacheinfo', `${entry.mode},${entry.sha},${entry.path}`], { env });
        }
      }
      return send(res, 201, { sha: sha(git(['write-tree'], { env })) });
    } finally {
      fs.rmSync(index, { force: true });
    }
  }
  if (route === `POST ${repo}/git/commits`) {
    const args = ['commit-tree', json.tree, '-m', json.message];
    for (const parent of json.parents || []) args.push('-p', parent);
    return send(res, 201, commitJson(sha(git(args))));
  }
  if ((match = /^PATCH \/repos\/demo\/site\/git\/refs\/heads\/(.+)$/.exec(route))) {
    const ref = `refs/heads/${decodeURIComponent(match[1])}`;
    let current;
    try {
      current = sha(git(['rev-parse', '--verify', '--quiet', ref]));
    } catch (_) {
      return send(res, 422, { message: 'Reference does not exist' });
    }
    try {
      git(['merge-base', '--is-ancestor', current, json.sha]);
    } catch (_) {
      return send(res, 422, { message: 'Update is not a fast forward' });
    }
    git(['update-ref', ref, json.sha, current]);
    return send(res, 200, { ref, object: { sha: json.sha, type: 'commit' } });
  }
  if (route === `POST ${repo}/git/refs`) {
    try {
      git(['rev-parse', '--verify', '--quiet', json.ref]);
      return send(res, 422, { message: 'Reference already exists' });
    } catch (_) {
      git(['update-ref', json.ref, json.sha]);
      return send(res, 201, { ref: json.ref, object: { sha: json.sha, type: 'commit' } });
    }
  }
  return send(res, 404, { message: `Not Found: ${route}` });
}

http
  .createServer((req, res) => {
    if (req.method === 'OPTIONS') return send(res, 204, {});
    const chunks = [];
    req.on('data', (chunk) => chunks.push(chunk));
    req.on('end', () => {
      try {
        handle(req, res, Buffer.concat(chunks));
      } catch (error) {
        gitRequests.lastError = { method: req.method, code: error.code, exit: error.status };
        gitRequests.lastStatus = 500;
        send(res, 500, { message: String(error.message || error) });
      }
    });
  })
  .listen(PORT, '127.0.0.1', () => console.log(`git-backed GitHub API on http://127.0.0.1:${PORT} for ${REPO}`));
