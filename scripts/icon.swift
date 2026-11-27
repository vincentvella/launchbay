// Draws app/assets/icon.png: `swift scripts/icon.swift app/assets/icon.png`.
import AppKit
import CoreGraphics

// Launchbay's icon: three bays (queue lanes) and a chevron launching from the middle one.
let size = 1024.0
let out = CommandLine.arguments[1]
let cs = CGColorSpace(name: CGColorSpace.sRGB)!
let ctx = CGContext(data: nil, width: Int(size), height: Int(size), bitsPerComponent: 8, bytesPerRow: 0,
                    space: cs, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
func rgb(_ r: Double, _ g: Double, _ b: Double, _ a: Double = 1) -> CGColor { CGColor(srgbRed: r/255, green: g/255, blue: b/255, alpha: a) }

// macOS icon grid: an 824pt rounded square centred on the 1024 canvas, with a soft drop shadow.
let tile = CGRect(x: 100, y: 100, width: 824, height: 824)
let shape = CGPath(roundedRect: tile, cornerWidth: 186, cornerHeight: 186, transform: nil)
ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: -14), blur: 34, color: rgb(0, 0, 0, 0.35))
ctx.addPath(shape); ctx.setFillColor(rgb(24, 38, 92)); ctx.fillPath()
ctx.restoreGState()

ctx.saveGState()
ctx.addPath(shape); ctx.clip()
let bg = CGGradient(colorsSpace: cs, colors: [rgb(64, 120, 255), rgb(30, 52, 140), rgb(16, 24, 66)] as CFArray, locations: [0, 0.55, 1])!
ctx.drawLinearGradient(bg, start: CGPoint(x: 300, y: 924), end: CGPoint(x: 724, y: 100), options: [.drawsBeforeStartLocation, .drawsAfterEndLocation])
// A faint glow behind the launch.
let glow = CGGradient(colorsSpace: cs, colors: [rgb(140, 190, 255, 0.55), rgb(140, 190, 255, 0)] as CFArray, locations: [0, 1])!
ctx.drawRadialGradient(glow, startCenter: CGPoint(x: 512, y: 600), startRadius: 0, endCenter: CGPoint(x: 512, y: 600), endRadius: 360, options: [])

// Three bays: rounded slots along the bottom, the middle one lit.
let bayY = 250.0, bayH = 70.0, bayW = 170.0, gap = 44.0
let left = 512 - bayW * 1.5 - gap
for i in 0..<3 {
  let r = CGRect(x: left + Double(i) * (bayW + gap), y: bayY, width: bayW, height: bayH)
  ctx.addPath(CGPath(roundedRect: r, cornerWidth: 35, cornerHeight: 35, transform: nil))
  ctx.setFillColor(i == 1 ? rgb(255, 255, 255) : rgb(255, 255, 255, 0.28))
  ctx.fillPath()
}

// The launch: a bold chevron above the lit bay, and a trail joining them.
let trail = CGMutablePath()
trail.move(to: CGPoint(x: 512, y: bayY + bayH + 34))
trail.addLine(to: CGPoint(x: 512, y: 560))
ctx.addPath(trail); ctx.setStrokeColor(rgb(255, 255, 255, 0.55)); ctx.setLineWidth(44); ctx.setLineCap(.round); ctx.strokePath()

let chevron = CGMutablePath()
chevron.move(to: CGPoint(x: 352, y: 560))
chevron.addLine(to: CGPoint(x: 512, y: 740))
chevron.addLine(to: CGPoint(x: 672, y: 560))
ctx.addPath(chevron); ctx.setStrokeColor(rgb(255, 255, 255)); ctx.setLineWidth(78); ctx.setLineCap(.round); ctx.setLineJoin(.round); ctx.strokePath()
ctx.restoreGState()

// A thin inner highlight on the tile's edge.
ctx.addPath(CGPath(roundedRect: tile.insetBy(dx: 2, dy: 2), cornerWidth: 184, cornerHeight: 184, transform: nil))
ctx.setStrokeColor(rgb(255, 255, 255, 0.16)); ctx.setLineWidth(4); ctx.strokePath()

let rep = NSBitmapImageRep(cgImage: ctx.makeImage()!)
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: out))
