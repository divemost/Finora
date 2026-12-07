// Puts the supplied Finora icon files (rust/apps/finora/assets/icons, the single copy of the brand kit's rasters) where
// the Electron build wants them. The files are copied byte for byte, nothing is redrawn.
//   build/icon.ico            Windows (16–256 px)
//   build/icon.icns           macOS
//   build/icons/NxN.png       Linux
//   build/icon.png            1024 px master (electron-builder fallback)
//   resources/icon.png        window icon at runtime
// Run: npm run icons
import { copyFileSync, mkdirSync } from 'node:fs'

const src = 'rust/apps/finora/assets/icons'

mkdirSync('build/icons', { recursive: true })
mkdirSync('resources', { recursive: true })

copyFileSync(`${src}/finora.ico`, 'build/icon.ico')
copyFileSync(`${src}/finora.icns`, 'build/icon.icns')
for (const s of [16, 32, 48, 64, 128, 256, 512, 1024]) copyFileSync(`${src}/icon-${s}.png`, `build/icons/${s}x${s}.png`)
copyFileSync(`${src}/icon-1024.png`, 'build/icon.png')
copyFileSync(`${src}/icon-512.png`, 'resources/icon.png')
console.log('Icons written to build/ and resources/')
