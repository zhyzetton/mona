//! TMDB 测试台：本地 Node 页面，用来直接调 TMDB v3 接口看返回结构。
//!
//! 页面只连 127.0.0.1，所有 TMDB 请求（含图片）都由这个进程转发，
//! 所以 api.themoviedb.org 需要代理时只在页面里填代理地址即可。
//!
//! 用法：node scripts/tmdb-playground/server.mjs [--port 5178]

import http from 'node:http';
import https from 'node:https';
import net from 'node:net';
import tls from 'node:tls';
import fs from 'node:fs';
import path from 'node:path';
import { once } from 'node:events';
import { fileURLToPath } from 'node:url';
import { createRequire } from 'node:module';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const PORT = Number(process.env.PORT || argValue('--port') || 5178);
const API_BASE = 'https://api.themoviedb.org/3';
const IMAGE_BASE = 'https://image.tmdb.org/t/p';
const MAX_BODY = 4 * 1024 * 1024;
const IMAGE_SIZES = new Set(['w45', 'w92', 'w154', 'w185', 'w300', 'w342', 'w500', 'w780', 'w1280', 'original']);

function argValue(flag) {
  const index = process.argv.indexOf(flag);
  return index > -1 ? process.argv[index + 1] : undefined;
}

// ---------- 从 mona 的数据库里读默认 token / 代理 ----------

function readDefaults() {
  const out = { token: '', proxy: '', language: 'zh-CN' };
  try {
    const { DatabaseSync } = createRequire(import.meta.url)('node:sqlite');
    const dir = process.env.APPDATA || path.join(process.env.HOME || '', '.config');
    const dbPath = path.join(dir, 'mona', 'mona.db');
    if (!fs.existsSync(dbPath)) return out;
    const db = new DatabaseSync(dbPath, { readOnly: true });
    const rows = db
      .prepare('select key, value from settings where key in (?, ?, ?)')
      .all('tmdb_token', 'tmdb_proxy', 'tmdb_language');
    db.close();
    for (const row of rows) {
      if (row.key === 'tmdb_token') out.token = row.value || '';
      if (row.key === 'tmdb_proxy') out.proxy = row.value || '';
      if (row.key === 'tmdb_language' && row.value) out.language = row.value;
    }
  } catch {
    // 没有 node:sqlite、库结构不同、或数据库被锁：都退回空配置，页面里手填。
  }
  return out;
}

// ---------- HTTP：直连 / 走 HTTP 代理 CONNECT ----------

function openTunnel(proxy, host, port) {
  return new Promise((resolve, reject) => {
    const proxyUrl = new URL(proxy);
    const socket = net.connect({
      host: proxyUrl.hostname,
      port: Number(proxyUrl.port || (proxyUrl.protocol === 'https:' ? 443 : 80)),
    });
    socket.setTimeout(8000, () => socket.destroy(new Error('连接代理超时')));

    socket.once('error', reject);
    socket.once('connect', () => {
      socket.setTimeout(0);
      const auth = proxyUrl.username
        ? `Proxy-Authorization: Basic ${Buffer.from(
            `${decodeURIComponent(proxyUrl.username)}:${decodeURIComponent(proxyUrl.password)}`,
          ).toString('base64')}\r\n`
        : '';
      socket.write(`CONNECT ${host}:${port} HTTP/1.1\r\nHost: ${host}:${port}\r\n${auth}\r\n`);

      let head = '';
      const onData = (chunk) => {
        head += chunk.toString('latin1');
        const end = head.indexOf('\r\n\r\n');
        if (end === -1) {
          if (head.length > 8192) {
            socket.off('data', onData);
            socket.destroy();
            reject(new Error('代理返回的响应头异常'));
          }
          return;
        }
        socket.off('data', onData);
        const line = head.slice(0, head.indexOf('\r\n'));
        if (!/^HTTP\/1\.[01] 200/.test(line)) {
          socket.destroy();
          reject(new Error(`代理拒绝 CONNECT：${line}`));
          return;
        }
        // CONNECT 之后同一段数据里可能已经带了 body 的开头，塞回 socket。
        const rest = head.slice(end + 4);
        if (rest) socket.unshift(Buffer.from(rest, 'latin1'));
        resolve(socket);
      };
      socket.on('data', onData);
    });
  });
}

/** 把请求固定发到已经建好的 socket 上（TLS 已握手完成）。 */
class FixedSocketAgent extends http.Agent {
  constructor(socket) {
    super({ keepAlive: false, maxSockets: 1 });
    this.socket = socket;
  }
  createConnection() {
    return this.socket;
  }
}

async function httpRequest(target, { method = 'GET', headers = {}, proxy = '', timeout = 25000 } = {}) {
  const url = new URL(target);
  const secure = url.protocol === 'https:';
  const port = Number(url.port || (secure ? 443 : 80));
  const startedAt = Date.now();

  let mod = http;
  const options = { method, path: url.pathname + url.search, headers: { Host: url.host, ...headers }, timeout };

  if (proxy.trim()) {
    const tunnel = await openTunnel(proxy.trim(), url.hostname, port);
    // CONNECT 建好的是明文隧道；HTTPS 要在这条隧道上再握一层 TLS。
    const socket = secure
      ? tls.connect({ socket: tunnel, servername: url.hostname, ALPNProtocols: ['http/1.1'] })
      : tunnel;
    if (secure) await once(socket, 'secureConnect');
    options.agent = new FixedSocketAgent(socket);
  } else if (secure) {
    mod = https;
    options.hostname = url.hostname;
    options.port = port;
  }

  const response = await new Promise((resolve, reject) => {
    const req = mod.request(options, (res) => {
      const chunks = [];
      let size = 0;
      res.on('data', (chunk) => {
        size += chunk.length;
        if (size <= MAX_BODY) chunks.push(chunk);
      });
      res.on('end', () =>
        resolve({ status: res.statusCode || 0, headers: res.headers, body: Buffer.concat(chunks) }),
      );
      res.on('error', reject);
    });
    req.setTimeout(timeout, () => req.destroy(new Error(`请求超时（${timeout}ms）`)));
    req.on('error', reject);
    req.end();
  });

  response.ms = Date.now() - startedAt;
  return response;
}

// ---------- 路由 ----------

function json(res, payload, status = 200) {
  const body = Buffer.from(JSON.stringify(payload));
  res.writeHead(status, { 'content-type': 'application/json; charset=utf-8', 'content-length': body.length });
  res.end(body);
}

async function handleTmdb(req, res, url) {
  const token = String(req.headers['x-tmdb-token'] || '').trim();
  const proxy = String(req.headers['x-tmdb-proxy'] || '').trim();
  const language = String(req.headers['x-tmdb-language'] || 'zh-CN').trim();
  const apiPath = url.searchParams.get('path') || '';

  if (!token) return json(res, { ok: false, status: 0, error: '未填写 TMDB Token（v4 Read Access Token）' }, 400);
  if (!/^\/[\w\-/{}]*$/.test(apiPath)) return json(res, { ok: false, status: 0, error: `路径不合法：${apiPath}` }, 400);

  const params = new URLSearchParams();
  for (const [key, value] of url.searchParams) {
    if (key !== 'path' && value !== '') params.set(key, value);
  }
  // 页面勾了「不带 language」时传 __none__，这里把它当成"明确不要语言参数"。
  const noLanguage = params.get('language') === '__none__';
  if (noLanguage) params.delete('language');
  if (!noLanguage && !params.has('language')) params.set('language', language);
  const target = `${API_BASE}${apiPath}?${params}`;

  try {
    const out = await httpRequest(target, {
      headers: { Authorization: `Bearer ${token}`, accept: 'application/json' },
      proxy,
    });
    const text = out.body.toString('utf8');
    let data;
    try {
      data = JSON.parse(text);
    } catch {
      data = text.slice(0, 2000);
    }
    json(res, { ok: out.status >= 200 && out.status < 300, status: out.status, ms: out.ms, url: target, data });
  } catch (err) {
    json(res, { ok: false, status: 0, error: String((err && err.message) || err), url: target });
  }
}

const imageCache = new Map();

async function handleImage(req, res, url) {
  const size = url.searchParams.get('size') || 'w342';
  const remote = url.searchParams.get('path') || '';
  const proxy = String(req.headers['x-tmdb-proxy'] || '').trim();

  if (!IMAGE_SIZES.has(size)) return json(res, { ok: false, error: `不支持的尺寸：${size}` }, 400);
  if (!/^\/[\w\-./]+$/.test(remote) || remote.includes('..')) {
    return json(res, { ok: false, error: `图片路径不合法：${remote}` }, 400);
  }

  const key = size + remote;
  let hit = imageCache.get(key);
  if (!hit) {
    // 图片 CDN 对突发并发会丢请求：这里退避重试两次，和 mona 的下载逻辑一致。
    let lastError = '';
    for (let attempt = 0; attempt < 3 && !hit; attempt++) {
      if (attempt > 0) await new Promise((resolve) => setTimeout(resolve, 250 * attempt));
      try {
        const out = await httpRequest(`${IMAGE_BASE}/${size}${remote}`, { proxy, timeout: 30000 });
        if (out.status === 200) {
          hit = { body: out.body, type: String(out.headers['content-type'] || 'image/jpeg') };
        } else {
          lastError = `HTTP ${out.status}`;
          if (out.status !== 429 && out.status < 500) break;
        }
      } catch (err) {
        lastError = String((err && err.message) || err);
      }
    }
    if (!hit) return json(res, { ok: false, error: `图片获取失败: ${lastError}` }, 502);
    if (imageCache.size > 300) imageCache.clear();
    imageCache.set(key, hit);
  }

  res.writeHead(200, { 'content-type': hit.type, 'cache-control': 'public, max-age=86400' });
  res.end(hit.body);
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url || '/', 'http://127.0.0.1');
  try {
    if (url.pathname === '/' || url.pathname === '/index.html') {
      const body = fs.readFileSync(path.join(HERE, 'index.html'));
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-cache' });
      return res.end(body);
    }
    if (url.pathname === '/api/config') return json(res, readDefaults());
    if (url.pathname === '/api/tmdb') return await handleTmdb(req, res, url);
    if (url.pathname === '/api/img') return await handleImage(req, res, url);

    res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8' });
    res.end('404');
  } catch (err) {
    json(res, { ok: false, error: String((err && err.message) || err) }, 500);
  }
});

server.listen(PORT, '127.0.0.1', () => {
  const defaults = readDefaults();
  console.log(`\n  TMDB Playground  →  http://127.0.0.1:${PORT}`);
  console.log(`  token  : ${defaults.token ? '已从 mona.db 载入' : '未找到，页面里手填'}`);
  console.log(`  proxy  : ${defaults.proxy || '（直连）'}`);
  console.log('  Ctrl+C 退出\n');
});
