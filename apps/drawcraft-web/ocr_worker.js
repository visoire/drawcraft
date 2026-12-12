/* DrawCraft text recognition worker.
 *
 * Reads the printed text of one page image off the main thread. Nothing is loaded until the first
 * job: the WebAssembly module (ocr/drawcraft-ocr-web_bg.wasm) and the two model files
 * (models/ocr/*.onnx). The models are data under CC BY-SA 4.0, see docs/THIRD_PARTY_MODELS.md; the
 * module checks both files by SHA-256 before it uses them.
 *
 * Messages in:  { type: 'read', id, width, height, rgba: ArrayBuffer }
 * Messages out: { type: 'done', id, json } or { type: 'error', id, message }
 */

// A tiny module that uses a SIMD instruction. Without SIMD one page takes minutes, so refuse.
const SIMD_PROBE = new Uint8Array([
  0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 123, 3, 2, 1, 0, 10, 10, 1, 8, 0, 65, 0, 253, 15, 253, 98, 11,
]);

const MODEL_FILES = ['text-detection.onnx', 'text-recognition.onnx'];

let reader = null;
let loading = null;

async function fetchModel(name) {
  const url = new URL('../models/ocr/' + name, import.meta.url);
  let response;
  try {
    // Ask the server whether a cached copy is still current: an older model under the same name
    // would be refused by the hash check until the browser cache expired.
    response = await fetch(url, { cache: 'no-cache' });
  } catch (err) {
    throw new Error('The text recognition files could not be downloaded. Check the connection and try again.');
  }
  if (!response.ok) {
    throw new Error('The text recognition files are not available on this server (' + response.status + ').');
  }
  return new Uint8Array(await response.arrayBuffer());
}

async function load() {
  if (typeof WebAssembly !== 'object' || !WebAssembly.validate(SIMD_PROBE)) {
    throw new Error('This browser is too old for text recognition. Update Safari, Chrome or Firefox.');
  }
  const [detection, recognition, glue] = await Promise.all([
    fetchModel(MODEL_FILES[0]),
    fetchModel(MODEL_FILES[1]),
    import('./drawcraft-ocr-web.js'),
  ]);
  await glue.default();
  try {
    reader = new glue.TextReader(detection, recognition);
  } catch (err) {
    throw new Error(String((err && err.message) || err));
  }
}

self.onmessage = async (event) => {
  const message = event.data;
  if (!message || message.type !== 'read') return;
  const id = message.id;
  try {
    if (!reader) {
      if (!loading) loading = load();
      try {
        await loading;
      } catch (err) {
        loading = null; // allow a later retry
        throw err;
      }
    }
    const json = reader.read(new Uint8Array(message.rgba), message.width, message.height);
    self.postMessage({ type: 'done', id, json });
  } catch (err) {
    self.postMessage({ type: 'error', id, message: String((err && err.message) || err) });
  }
};
