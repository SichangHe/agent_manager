/** JSON values in localStorage; every access tolerates private mode or blocked storage. */
export const store = {
  get(key, fallback) { try { const v = localStorage.getItem(key); return v === null ? fallback : JSON.parse(v); } catch { return fallback; } },
  /** Returns whether it was kept: storage may be full or blocked. */
  set(key, value) { try { localStorage.setItem(key, JSON.stringify(value)); return true; } catch { return false; } },
};
