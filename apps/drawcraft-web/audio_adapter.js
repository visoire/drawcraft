/* Sound for DrawCraft: microphone capture, device-local storage and playback.
 * Plain browser glue, no application logic. Every function returns at once; the application reads
 * what happened with drain().
 *
 * Recordings are written to IndexedDB one second at a time, so closing the tab loses at most the
 * last second. Nothing is sent anywhere.
 */
(function () {
  'use strict';

  const DB_NAME = 'drawcraft-audio';
  const MAX_MS = 3 * 60 * 60 * 1000;
  // MPEG-4 first: it is what plays everywhere else.
  const TYPES = ['audio/mp4', 'audio/webm;codecs=opus', 'audio/webm', 'audio/ogg;codecs=opus'];

  let database = null;
  let session = null; // the running recording
  let player = null; // { id, audio, url, target, wantPlay, ready }
  let element = null; // one element for all sounds, so it stays unlocked
  const finished = [];
  const failed = [];

  function supported() {
    return !!(window.indexedDB && window.MediaRecorder
      && navigator.mediaDevices && navigator.mediaDevices.getUserMedia);
  }

  function db() {
    if (!database) {
      database = new Promise((resolve, reject) => {
        const open = indexedDB.open(DB_NAME, 1);
        open.onupgradeneeded = () => {
          open.result.createObjectStore('meta');
          open.result.createObjectStore('chunks');
        };
        open.onsuccess = () => resolve(open.result);
        open.onerror = () => {
          database = null;
          reject(open.error);
        };
      });
    }
    return database;
  }

  function transaction(mode, work) {
    return db().then((d) => new Promise((resolve, reject) => {
      const tx = d.transaction(['meta', 'chunks'], mode);
      const result = work(tx.objectStore('meta'), tx.objectStore('chunks'));
      tx.oncomplete = () => resolve(result && result.result);
      tx.onerror = () => reject(tx.error);
      tx.onabort = () => reject(tx.error);
    }));
  }

  const chunksOf = (id) => IDBKeyRange.bound([id, 0], [id, Number.MAX_SAFE_INTEGER]);

  function reason(error) {
    const name = error && error.name;
    if (name === 'NotAllowedError' || name === 'SecurityError') return 'The microphone was not allowed.';
    if (name === 'NotFoundError') return 'No microphone was found.';
    if (name === 'NotReadableError') return 'The microphone is in use by another app.';
    if (name === 'QuotaExceededError') return 'There is no room left on this device for the recording.';
    return 'The recording could not be made.';
  }

  function release(rec) {
    if (rec.stream) rec.stream.getTracks().forEach((track) => track.stop());
    if (session === rec) session = null;
  }

  function fail(rec, message) {
    if (rec.done) return;
    rec.done = true;
    failed.push([rec.id, message]);
    if (rec.recorder && rec.recorder.state !== 'inactive') rec.recorder.stop();
    release(rec);
  }

  function elapsed(rec) {
    return rec.startedAt === null ? 0 : Math.round(performance.now() - rec.startedAt);
  }

  function start(rec, stream) {
    rec.stream = stream;
    if (rec.cancelled) {
      fail(rec, 'The recording was cancelled.');
      return;
    }
    const type = TYPES.find((t) => MediaRecorder.isTypeSupported(t));
    const recorder = new MediaRecorder(stream, type ? { mimeType: type } : {});
    rec.recorder = recorder;
    rec.mime = (recorder.mimeType || type || 'audio/webm').split(';')[0];
    let sequence = 0;
    let written = transaction('readwrite', (meta) => meta.put({ mime: rec.mime }, rec.id));
    recorder.ondataavailable = (event) => {
      if (!event.data || !event.data.size) return;
      const key = [rec.id, sequence++];
      written = written
        .then(() => transaction('readwrite', (meta, chunks) => chunks.put(event.data, key)));
      written.catch((error) => fail(rec, reason(error)));
    };
    recorder.onerror = (event) => fail(rec, reason(event.error));
    recorder.onstop = () => {
      const duration = elapsed(rec);
      release(rec);
      written.then(() => {
        if (rec.done) return;
        rec.done = true;
        finished.push([rec.id, duration, rec.mime]);
      }, () => {});
    };
    recorder.onstart = () => {
      rec.startedAt = performance.now();
    };
    recorder.start(1000);
  }

  function record(id) {
    const rec = { id, startedAt: null, stream: null, recorder: null, mime: '', done: false, cancelled: false };
    session = rec;
    navigator.mediaDevices.getUserMedia({ audio: true }).then(
      (stream) => {
        try {
          start(rec, stream);
        } catch (error) {
          fail(rec, reason(error));
        }
      },
      (error) => fail(rec, reason(error))
    );
  }

  function stop() {
    const rec = session;
    if (!rec) return;
    if (rec.recorder && rec.recorder.state !== 'inactive') rec.recorder.stop();
    else if (!rec.recorder) {
      // Still waiting for permission.
      rec.cancelled = true;
      fail(rec, 'The recording was cancelled.');
    }
  }

  function close() {
    if (!player) return;
    const { audio, url } = player;
    player = null;
    audio.onloadedmetadata = audio.ondurationchange = audio.onerror = null;
    audio.pause();
    audio.removeAttribute('src');
    audio.load();
    if (url) URL.revokeObjectURL(url);
  }

  function begin(current) {
    current.audio.currentTime = current.target / 1000;
    current.ready = true;
    if (!current.wantPlay) return;
    current.audio.play().catch((error) => {
      // Some browsers only start sound from a tap: the next one starts it.
      if (error && error.name === 'NotAllowedError') {
        window.addEventListener('pointerup', () => {
          if (player === current && current.wantPlay) current.audio.play().catch(() => {});
        }, { once: true, capture: true });
      }
    });
  }

  function play(id, atMs) {
    if (player && player.id === id) {
      player.target = atMs;
      player.wantPlay = true;
      if (player.ready) begin(player);
      return;
    }
    close();
    if (!element) element = new Audio();
    const current = { id, audio: element, url: '', target: atMs, wantPlay: true, ready: false };
    player = current;
    const broken = () => {
      if (player !== current) return;
      close();
      failed.push([id, 'This recording cannot be played here.']);
    };
    let meta;
    transaction('readonly', (store) => store.get(id))
      .then((found) => {
        meta = found;
        return transaction('readonly', (store, chunks) => chunks.getAll(chunksOf(id)));
      })
      .then((parts) => {
        if (player !== current) return;
        if (!meta || !parts || !parts.length) {
          close();
          failed.push([id, 'The sound of this recording is not on this device.']);
          return;
        }
        current.url = URL.createObjectURL(new Blob(parts, { type: meta.mime }));
        const audio = current.audio;
        audio.onerror = broken;
        audio.onloadedmetadata = () => {
          if (Number.isFinite(audio.duration)) {
            begin(current);
            return;
          }
          // Recorded WebM carries no length: seeking far past the end makes the browser find it.
          audio.ondurationchange = () => {
            if (!Number.isFinite(audio.duration)) return;
            audio.ondurationchange = null;
            begin(current);
          };
          audio.currentTime = 1e101;
        };
        audio.src = current.url;
      })
      .catch(broken);
  }

  function pause() {
    if (!player) return;
    player.wantPlay = false;
    player.audio.pause();
  }

  function remove(id) {
    if (player && player.id === id) close();
    transaction('readwrite', (meta, chunks) => {
      meta.delete(id);
      chunks.delete(chunksOf(id));
    }).catch((error) => console.warn('Recording not deleted:', error));
  }

  function store(id, mime, bytes) {
    // Copied: the bytes belong to the application and are reused after this call.
    const blob = new Blob([bytes.slice()], { type: mime });
    transaction('readwrite', (meta, chunks) => {
      meta.put({ mime }, id);
      chunks.put(blob, [id, 0]);
    }).catch((error) => failed.push([id, reason(error)]));
  }

  function playback() {
    if (!player) return null;
    const audio = player.audio;
    const duration = player.ready && Number.isFinite(audio.duration) ? audio.duration : 0;
    const position = player.ready ? audio.currentTime * 1000 : player.target;
    return {
      id: player.id,
      position_ms: Math.max(0, Math.round(position)),
      duration_ms: Math.round(duration * 1000),
      paused: player.ready ? audio.paused : !player.wantPlay,
    };
  }

  function drain() {
    let recording = null;
    if (session && !session.done && session.startedAt !== null) {
      recording = [session.id, elapsed(session)];
      if (recording[1] >= MAX_MS) stop();
    }
    if (!recording && !player && !finished.length && !failed.length) return '';
    return JSON.stringify({
      recording,
      finished: finished.splice(0),
      failed: failed.splice(0),
      playback: playback(),
    });
  }

  window.drawcraftAudio = { supported, record, stop, play, pause, close, remove, store, drain };
})();
