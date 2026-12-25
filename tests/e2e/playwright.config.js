module.exports = {
  timeout: 30000,
  workers: 1,
  use: { baseURL: 'http://localhost:18090', channel: process.env.E2E_CHANNEL || undefined, viewport: { width: 1360, height: 900 } },
};
