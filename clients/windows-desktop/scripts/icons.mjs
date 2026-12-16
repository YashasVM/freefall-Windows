// Reuse the project's MIT-licensed mark. PNG-compressed ICO entries support alpha at every DPI.
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { Resvg } from '@resvg/resvg-js'

const mark = readFileSync('../../docs/favicon.svg')
const sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
const header = Buffer.alloc(6 + 16 * sizes.length)
header.writeUInt16LE(1, 2)
header.writeUInt16LE(sizes.length, 4)
let offset = header.length
const images = sizes.map((size, i) => {
  const png = new Resvg(mark, { fitTo: { mode: 'width', value: size } }).render().asPng()
  const pos = 6 + 16 * i
  header[pos] = header[pos + 1] = size % 256
  header.writeUInt16LE(1, pos + 4)
  header.writeUInt16LE(32, pos + 6)
  header.writeUInt32LE(png.length, pos + 8)
  header.writeUInt32LE(offset, pos + 12)
  offset += png.length
  return png
})
mkdirSync('icons', { recursive: true })
writeFileSync('icons/icon.ico', Buffer.concat([header, ...images]))
writeFileSync('ui/mark.svg', mark)
