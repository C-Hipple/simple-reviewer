import { loadConfig } from './config.ts';
import { log } from './log.ts';
import { createAppServer } from './server.ts';

const config = loadConfig();
const { server, reviewer } = createAppServer(config);

server.listen(config.port, config.host, () => {
  const base = `http://${config.host === '0.0.0.0' ? 'localhost' : config.host}:${config.port}`;
  log.info(`listening on ${base} (webhook endpoint: POST ${base}/webhook)`);
  if (reviewer()) log.info(`dashboard: ${base}/`);
  else log.warn(`GitHub App not configured: open ${base}/setup to create one`);
});

const shutdown = () => {
  log.info('shutting down');
  server.close();
  process.exit(0);
};
process.on('SIGINT', shutdown);
process.on('SIGTERM', shutdown);
