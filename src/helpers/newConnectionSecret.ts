function generateSecret(length: number) {
  const array = new Uint8Array(length);
  globalThis.crypto.getRandomValues(array);
  return Array.from(array, byte => byte.toString(16).padStart(2, '0')).join('');
}

export default function newConnectionSecret() {
  return generateSecret(32);
}