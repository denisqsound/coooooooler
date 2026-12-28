// Draws AppIcon.icns: the rotor from the window, colored with its heat scale.
// Usage: swift assets/make_icon.swift assets/AppIcon.icns
import AppKit

func color(_ hex: UInt32) -> NSColor {
  NSColor(
    srgbRed: CGFloat(hex >> 16 & 0xFF) / 255, green: CGFloat(hex >> 8 & 0xFF) / 255,
    blue: CGFloat(hex & 0xFF) / 255, alpha: 1)
}

let heat = [0x5AA6EE, 0x4FC1B0, 0xF2B84B, 0xF57D47, 0xF04B4F].map { color(UInt32($0)) }

func heatColor(_ t: CGFloat) -> NSColor {
  let position = t * CGFloat(heat.count - 1)
  let index = min(Int(position), heat.count - 2)
  return heat[index].blended(withFraction: position - CGFloat(index), of: heat[index + 1])!
}

func draw(size: CGFloat) {
  let context = NSGraphicsContext.current!.cgContext
  context.scaleBy(x: size / 1024, y: size / 1024)

  let plate = NSBezierPath(
    roundedRect: NSRect(x: 100, y: 100, width: 824, height: 824), xRadius: 186, yRadius: 186)
  NSGradient(starting: color(0x3A3C40), ending: color(0x202123))!.draw(in: plate, angle: -90)

  let center = NSPoint(x: 512, y: 512)
  // Fewer blades than in the window, so that they survive at 16 pixels.
  let blades = 23
  for blade in 0..<blades {
    let t = CGFloat(blade) / CGFloat(blades)
    let path = NSBezierPath()
    path.lineWidth = 30
    path.lineCapStyle = .round
    for step in 0...12 {
      let s = CGFloat(step) / 12
      let radius = 150 + 165 * s
      let angle = .pi / 2 - 2 * .pi * t - 0.5 * s * s
      let point = NSPoint(x: center.x + cos(angle) * radius, y: center.y + sin(angle) * radius)
      step == 0 ? path.move(to: point) : path.line(to: point)
    }
    heatColor(t).setStroke()
    path.stroke()
  }
  color(0xF2F2F3).setFill()
  NSBezierPath(ovalIn: NSRect(x: 512 - 62, y: 512 - 62, width: 124, height: 124)).fill()
}

let output = URL(fileURLWithPath: CommandLine.arguments[1])
let iconset = FileManager.default.temporaryDirectory
  .appendingPathComponent("AppIcon-\(ProcessInfo.processInfo.processIdentifier).iconset")
try FileManager.default.createDirectory(at: iconset, withIntermediateDirectories: true)
for points in [16, 32, 128, 256, 512] {
  for scale in [1, 2] {
    let pixels = points * scale
    let image = NSBitmapImageRep(
      bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels, bitsPerSample: 8,
      samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
      bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: image)
    draw(size: CGFloat(pixels))
    NSGraphicsContext.restoreGraphicsState()
    let name = "icon_\(points)x\(points)\(scale == 2 ? "@2x" : "").png"
    try image.representation(using: .png, properties: [:])!
      .write(to: iconset.appendingPathComponent(name))
  }
}
let iconutil = Process()
iconutil.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
iconutil.arguments = ["-c", "icns", iconset.path, "-o", output.path]
try iconutil.run()
iconutil.waitUntilExit()
try FileManager.default.removeItem(at: iconset)
exit(iconutil.terminationStatus)
