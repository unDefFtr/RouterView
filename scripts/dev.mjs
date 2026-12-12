import { execFileSync, spawn } from 'node:child_process'
import { createHash, randomBytes } from 'node:crypto'
import { closeSync, existsSync, mkdirSync, openSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { setTimeout as delay } from 'node:timers/promises'

const windows = process.platform === 'win32'
const vite = resolve('frontend/node_modules/vite/bin/vite.js')

function installDependencies() {
  const manifest = readFileSync('frontend/package.json')
  const hash = createHash('sha256').update(manifest).update(readFileSync('frontend/pnpm-lock.yaml'))
  for (const patch of Object.values(JSON.parse(manifest).pnpm.patchedDependencies)) {
    hash.update(readFileSync(join('frontend', patch)))
  }
  const stamp = 'frontend/node_modules/.routerview-deps'
  const fingerprint = hash.update(`${process.platform}-${process.arch}-${process.version}`).digest('hex')
  if (existsSync(vite) && existsSync(stamp) && readFileSync(stamp, 'utf8') === fingerprint) return

  const args = ['--dir', 'frontend', 'install', '--frozen-lockfile']
  if (windows) execFileSync('cmd.exe', ['/d', '/c', 'pnpm', ...args], { stdio: 'inherit' })
  else execFileSync('pnpm', args, { stdio: 'inherit' })
  writeFileSync(stamp, fingerprint)
}

function backendEnvironment() {
  const db = resolve(process.env.DB_PATH ?? 'secrets/routerview-dev.db')
  const key = resolve(process.env.ROUTERVIEW_MASTER_KEY_FILE ?? 'secrets/routerview-dev-master-key')
  mkdirSync(dirname(db), { recursive: true, mode: 0o700 })
  mkdirSync('secrets', { recursive: true, mode: 0o700 })
  if (!existsSync(key)) {
    if (existsSync(db) || process.env.ROUTERVIEW_MASTER_KEY_FILE) {
      throw new Error(`Restore the missing master key at ${key}`)
    }
    // Restrict the Windows file before writing any key material.
    const fd = openSync(key, 'wx', 0o600)
    try {
      if (windows) {
        const user = execFileSync('whoami', { encoding: 'utf8' }).trim()
        execFileSync('icacls', [key, '/inheritance:r', '/grant:r', `${user}:(F)`])
      }
      writeFileSync(fd, randomBytes(32))
    } finally {
      closeSync(fd)
    }
  }
  if (statSync(key).size !== 32) throw new Error(`Expected a 32-byte master key at ${key}`)
  return {
    PUBLIC_ORIGIN: 'http://localhost:5173',
    SERVER_PORT: '3001',
    SETUP_PORT: '3002',
    SETUP_TOKEN_FILE: resolve('secrets/routerview-dev-setup-token'),
    TRUSTED_PROXY_CIDRS: '',
    RUST_LOG: 'info',
    ...process.env,
    DB_PATH: db,
    ROUTERVIEW_MASTER_KEY_FILE: key,
  }
}

async function serve(mode) {
  const children = new Set()
  function stop(code) {
    if (process.exitCode !== undefined) return
    process.exitCode = code
    for (const child of children) child.kill()
  }
  function start(name, command, args, options) {
    const child = spawn(command, args, { ...options, stdio: ['ignore', 'pipe', 'pipe'] })
    children.add(child)
    for (const stream of ['stdout', 'stderr']) {
      createInterface({ input: child[stream] }).on('line', line => {
        process[stream].write(`[${name}] ${line}\n`)
      })
    }
    child.on('error', error => {
      console.error(error.message)
      stop(1)
    })
    child.on('exit', code => {
      children.delete(child)
      stop(code ?? 1)
    })
  }

  process.on('SIGINT', () => stop(0))
  process.on('SIGTERM', () => stop(0))
  // Spawn both servers directly so shutdown also works without Unix process groups.
  if (mode !== 'frontend') {
    const env = backendEnvironment()
    execFileSync('cargo', ['build', '--locked', '--package', 'routerview-backend'], { stdio: 'inherit' })
    const metadata = execFileSync('cargo', ['metadata', '--locked', '--no-deps', '--format-version', '1'])
    const binary = join(JSON.parse(metadata).target_directory, 'debug', 'routerview-backend')
    start('backend', windows ? `${binary}.exe` : binary, [], { env })
    if (mode === 'backend') return

    // Vite advertises the URL immediately. The first page load needs /api/auth/status.
    const ready = `http://127.0.0.1:${env.SERVER_PORT}/api/ready`
    const deadline = Date.now() + 60_000
    while (process.exitCode === undefined) {
      try {
        const response = await fetch(ready, { method: 'HEAD', signal: AbortSignal.timeout(1000) })
        if (response.ok) break
      } catch (error) {
        if (error.cause?.code !== 'ECONNREFUSED' && error.name !== 'TimeoutError') {
          console.error(error.message)
          return stop(1)
        }
      }
      if (Date.now() >= deadline) {
        console.error(`Timed out waiting for ${ready}`)
        return stop(1)
      }
      await delay(200)
    }
  }
  if (process.exitCode === undefined) {
    start('frontend', process.execPath, [vite, '--strictPort'], { cwd: 'frontend' })
  }
}

const mode = process.argv[2]
if (mode === 'deps') installDependencies()
else await serve(mode)
