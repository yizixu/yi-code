import { resourceManager } from '@kit.LocalizationKit';

// .invalid is reserved. All requests to this origin are answered by the HAP.
export const START_URL: string = 'https://yi-code.invalid/';
const RAW_ROOT: string = 'nsh-web/';
const PAGE_CSP: string = "script-src 'self' 'wasm-unsafe-eval'; connect-src 'self' https: wss:; frame-src 'none'; form-action 'self'; object-src 'none'; base-uri 'none'";

const MIME_TYPES: Record<string, string> = {
  'html': 'text/html',
  'css': 'text/css',
  'js': 'text/javascript',
  'wasm': 'application/wasm',
  'webmanifest': 'application/manifest+json',
  'txt': 'text/plain',
  'png': 'image/png'
};

export function matchesLocalUrl(url: string): boolean {
  return url.startsWith(START_URL);
}

function resourcePath(url: string): string | undefined {
  const encoded = url.substring(START_URL.length).split(/[?#]/, 1)[0];
  try {
    const segments = encoded.split('/');
    if (segments[segments.length - 1] === '') {
      segments.pop();
    }
    return segments.map((segment: string) => {
      const decoded = decodeURIComponent(segment);
      if (decoded === '' || decoded === '.' || decoded === '..' || /[\/\\\x00-\x1f\x7f]/.test(decoded)) {
        throw new Error('Invalid resource path');
      }
      return decoded;
    }).join('/');
  } catch (_) {
    return undefined;
  }
}

function readResource(resources: resourceManager.ResourceManager | undefined, path: string): ArrayBuffer | undefined {
  try {
    const bytes = resources?.getRawFileContentSync(RAW_ROOT + path);
    if (bytes === undefined) {
      return undefined;
    }
    if (bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength) {
      return bytes.buffer;
    }
    return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
  } catch (_) {
    return undefined;
  }
}

function response(code: number, reason: string, mime: string, body: ArrayBuffer | string): WebResourceResponse {
  const headers: Header[] = [
    { headerKey: 'Content-Type', headerValue: mime },
    { headerKey: 'X-Content-Type-Options', headerValue: 'nosniff' },
    { headerKey: 'Cache-Control', headerValue: 'no-store' }
  ];
  if (mime === 'text/html') {
    headers.push({ headerKey: 'Content-Security-Policy', headerValue: PAGE_CSP });
  }
  if (code === 405) {
    headers.push({ headerKey: 'Allow', headerValue: 'GET, HEAD' });
  }
  const result = new WebResourceResponse();
  result.setResponseCode(code);
  result.setReasonMessage(reason);
  result.setResponseHeader(headers);
  result.setResponseMimeType(mime);
  result.setResponseData(body);
  result.setResponseIsReady(true);
  return result;
}

export function interceptRequest(request: WebResourceRequest,
  resources: resourceManager.ResourceManager | undefined): WebResourceResponse | null {
  const url = request.getRequestUrl();
  if (!matchesLocalUrl(url)) {
    return request.isMainFrame() || url.startsWith('http:') ? response(403, 'Forbidden', 'text/plain', '') : null;
  }
  const method = request.getRequestMethod();
  if (method !== 'GET' && method !== 'HEAD') {
    return response(405, 'Method Not Allowed', 'text/plain', '');
  }
  const path = resourcePath(url);
  if (path === undefined) {
    return response(400, 'Bad Request', 'text/plain', '');
  }

  const file = path || 'index.html';
  const data = readResource(resources, file);
  if (data === undefined) {
    return response(404, 'Not Found', 'text/plain', '');
  }
  const extension = file.includes('.') ? file.substring(file.lastIndexOf('.') + 1).toLowerCase() : '';
  return response(200, 'OK', MIME_TYPES[extension] ?? 'application/octet-stream', method === 'HEAD' ? '' : data);
}
