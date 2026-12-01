// Golden oracle for the `/mobile` QR port. Legacy renders both URLs with
// qrcode@1.5.4's utf8 renderer at error-correction level L
// (`src/commands/mobile/mobile.tsx:50-56`); this probe dumps the symbol
// metadata plus the exact half-block text so the Rust encoder can be compared
// byte for byte.
import { createRequire } from 'node:module'

const require = createRequire(import.meta.url)
const QRCode = require('qrcode')

const urls = [
  'https://apps.apple.com/app/claude-by-anthropic/id6473753684',
  'https://play.google.com/store/apps/details?id=com.anthropic.claude',
  // A mask != 0 sample: the two app-store URLs both land on known masks, but a
  // plain https URL exercises another mask/version combination.
  'https://example.com/a',
]

for (const url of urls) {
  const symbol = QRCode.create(url, { errorCorrectionLevel: 'L' })
  const text = await QRCode.toString(url, {
    type: 'utf8',
    errorCorrectionLevel: 'L',
  })
  const segments = (symbol.segments ?? []).map(segment => ({
    mode: segment.mode.id,
    length: segment.getLength(),
  }))
  console.log(
    JSON.stringify({
      url,
      version: symbol.version,
      mask: symbol.maskPattern,
      size: symbol.modules.size,
      segments,
      lines: text.split('\n'),
    }),
  )
}
