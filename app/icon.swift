import AppKit

// Work in points centered on the tile, with positive y pointing up.
func drawIcon(in context: CGContext) {
    let space = CGColorSpace(name: CGColorSpace.sRGB)!
    func color(_ rgb: UInt32, _ alpha: CGFloat = 1) -> CGColor {
        CGColor(colorSpace: space, components: [
            CGFloat(rgb >> 16) / 255, CGFloat((rgb >> 8) & 255) / 255,
            CGFloat(rgb & 255) / 255, alpha,
        ])!
    }
    func point(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: x, y: y) }
    func clipped(_ path: CGPath, _ paint: () -> Void) {
        context.saveGState()
        context.addPath(path)
        context.clip(using: .evenOdd)
        paint()
        context.restoreGState()
    }
    func gradient(_ path: CGPath, _ from: CGPoint, _ to: CGPoint, _ stops: [UInt32]) {
        clipped(path) {
            let colors = stops.map { color($0) }
            context.drawLinearGradient(
                CGGradient(colorsSpace: space, colors: colors as CFArray, locations: nil)!,
                start: from, end: to, options: [.drawsBeforeStartLocation, .drawsAfterEndLocation])
        }
    }
    func light(_ center: CGPoint, _ radius: CGFloat, _ rgb: UInt32, _ alpha: CGFloat) {
        let colors = [color(rgb, alpha), color(rgb, 0)]
        context.drawRadialGradient(
            CGGradient(colorsSpace: space, colors: colors as CFArray, locations: nil)!,
            startCenter: center, startRadius: 0, endCenter: center, endRadius: radius, options: [])
    }
    func shadow(_ path: CGPath, _ y: CGFloat, _ blur: CGFloat, _ rgb: UInt32, _ alpha: CGFloat) {
        context.saveGState()
        context.setShadow(offset: CGSize(width: 0, height: y), blur: blur, color: color(rgb, alpha))
        context.setFillColor(color(rgb))
        context.addPath(path)
        context.fillPath(using: .evenOdd)
        context.restoreGState()
    }

    // Four continuous corners, with the standard inset for a macOS app tile.
    context.translateBy(x: 512, y: 512)
    let tile = CGMutablePath()
    tile.move(to: point(0, 412))
    for corner in 0..<4 {
        let rotation = CGAffineTransform(rotationAngle: -CGFloat(corner) * .pi / 2)
        tile.addLine(to: point(132, 412), transform: rotation)
        tile.addCurve(to: point(412, 132), control1: point(356, 412),
                      control2: point(412, 356), transform: rotation)
    }
    tile.closeSubpath()
    context.addPath(tile)
    context.clip()
    gradient(tile, point(-90, 412), point(90, -412), [0x192e54, 0x081430, 0x03091c])
    light(point(-190, 375), 505, 0x487ccc, 0.29)
    light(point(110, -165), 378, 0x1245cd, 0.4)
    context.addPath(tile)
    context.setStrokeColor(color(0xbaddff, 0.17))
    context.setLineWidth(6)
    context.strokePath()

    let bounds = CGRect(x: -400, y: -400, width: 800, height: 800)
    context.interpolationQuality = .high
    context.draw(syrup, in: bounds)

    // Offset the front and back lips to expose the bore and the cobalt outer wall.
    func ring(_ outer: CGFloat, _ top: CGFloat, _ inner: CGFloat, _ bore: CGFloat) -> CGPath {
        let path = CGMutablePath()
        path.addEllipse(in: CGRect(x: -outer, y: top - outer, width: outer * 2, height: outer * 2))
        path.addEllipse(in: CGRect(x: -inner, y: bore - inner, width: inner * 2, height: inner * 2))
        return path
    }
    let body = ring(286, -7, 120, -7)
    shadow(body, -18, 34, 0x000215, 0.85)
    context.interpolationQuality = .high
    context.draw(glaze, in: CGRect(x: -304, y: -304, width: 608, height: 608))

    // Candy rods with a cast shadow, a curved sugar shell and a softbox reflection.
    func sugar(_ x: CGFloat, _ y: CGFloat, _ angle: CGFloat, _ length: CGFloat, _ palette: [UInt32]) {
        context.saveGState()
        context.translateBy(x: x, y: y)
        context.rotate(by: angle * .pi / 180)
        let rod = CGPath(roundedRect: CGRect(x: -length/2, y: -10, width: length, height: 20),
                         cornerWidth: 10, cornerHeight: 10, transform: nil)
        shadow(rod, -4, 6, 0x273163, 0.42)
        gradient(rod, point(0, 10), point(0, -10), palette)
        clipped(rod) {
            light(point(-length/2+9, 4), 12, 0xffffff, 0.56)
            light(point(length/2, -5), 11, palette.last!, 0.6)
            context.setLineCap(.round)
            context.setLineWidth(2.8)
            context.setStrokeColor(color(0xffffff, 0.7))
            context.move(to: point(-length/2+9, 5))
            context.addLine(to: point(length/2-13, 5))
            context.strokePath()
        }
        context.restoreGState()
    }
    let pink: [UInt32] = [0xff599d, 0xff9fca, 0xff458b, 0xf50c6c, 0xbc0b53]
    let coral: [UInt32] = [0xff654c, 0xffb08f, 0xff5447, 0xff343f, 0xc61b41]
    let lemon: [UInt32] = [0xffb119, 0xfff471, 0xffda16, 0xffb400, 0xdf7400]
    let blue: [UInt32] = [0x5463f8, 0x94afff, 0x546aff, 0x4140ed, 0x2915a3]
    let aqua: [UInt32] = [0x00befa, 0x88ffff, 0x0be3ff, 0x00aaf6, 0x006ac6]
    sugar(-150, 155, -32, 48, pink)
    sugar(-73, 222, 51, 41, aqua)
    sugar(5, 191, -17, 44, lemon)
    sugar(82, 217, -49, 47, coral)
    sugar(146, 142, 35, 43, blue)
    sugar(212, 91, -61, 45, pink)
    sugar(-220, 80, 58, 44, lemon)
    sugar(-185, 16, -39, 41, blue)
    sugar(-227, -57, 21, 47, coral)
    sugar(-156, -122, 61, 40, aqua)
    sugar(8, -203, 25, 47, pink)
    sugar(96, -177, -44, 43, lemon)
    sugar(175, -132, 26, 45, coral)
    sugar(201, -50, -54, 41, aqua)

    // The near arc casts a shadow onto the glaze.
    var turn = CGAffineTransform(rotationAngle: CGFloat.pi * 0.18)
    let near = CGPath(rect: CGRect(x: -348, y: -350, width: 696, height: 350),
                      transform: &turn)
    clipped(near) {
        clipped(body) {
            context.setShadow(offset: CGSize(width: 2, height: -9), blur: 13, color: color(0x591907, 0.64))
            context.draw(syrup, in: bounds)
        }
        context.draw(syrup, in: bounds)
    }
}

typealias RGB = SIMD3<Double>
func sat(_ a: Double) -> Double { min(1, max(0, a)) }
func mix(_ a: RGB, _ b: RGB, _ f: Double) -> RGB { a + (b-a)*sat(f) }
func bell(_ x: Double) -> Double { exp(-x*x) }

// Model the two rolling edges of the icing as a height field on the torus.
func surface(_ x: Double, _ y: Double) -> (z: Double, edge: Double) {
    let r = hypot(x,y-11), a = atan2(y-11,x)
    var outside = 264 + 4*sin(7*a+1) + 4*cos(11*a) + 2*sin(16*a) - 2*sin(a)
    for (theta, width, depth) in [(-0.43,0.068,21.0),(-1.05,0.094,28.0),
                                  (-1.75,0.073,21.0),(-2.32,0.086,20.0),(-2.94,0.075,16.0)] {
        let v = (a-theta)/width
        outside += depth*1.12*exp(-v*v*v*v*0.62)
    }
    let inside = 141 - 5*sin(a) + 4*sin(6*a) + 3*cos(9*a+1) + 2*sin(13*a)
    let d = min(outside-r,r-inside)
    let u = (r-203)/88
    let cap = 83*sqrt(0.5*(1-u*u+hypot(1-u*u,0.19))) + 2.2*sin(a*5+u) + 1.6*cos(a*9-2*u)
    return (cap - 15*exp(-max(0,d)/8),d)
}

func shade(_ x: Double, _ y: Double, _ r: Double) -> RGB {
    let (_,d) = surface(x,y)
    let u = (r-203)/83
    let side = u*(-0.46*x+0.89*(y+7))/r
    let crumb = sin(x*31+y*79)*sin(x*12-y*58) + sin(x*1.4)*cos(y*1.7)
    var dough = mix(RGB(126,47,18),RGB(255,180,64),0.73+0.48*side-0.36*pow(u,8))
    dough += RGB(34,43,36)*bell((abs(u)-0.82)/0.16) + RGB(repeating: crumb*5)
    dough = mix(dough,RGB(91,32,23),0.76*exp(min(0,d/8)))
    dough += RGB(47,54,61)*pow(abs(u),24)
    if d < 0 { return dough }
    let dx = (surface(x-0.5,y).z - surface(x+0.5,y).z)
    let dy = (surface(x,y-0.5).z - surface(x,y+0.5).z)
    let nz = 1/sqrt(1+dx*dx+dy*dy), nx = dx*nz, ny = dy*nz
    let key = -0.43*nx + 0.69*ny + 0.58*nz
    let t = 0.26 + 0.47*key + 0.28*nz + 0.00039*y
    var cream = mix(RGB(93,118,206),RGB(209,224,255),t*1.72)
    cream = mix(cream,RGB(255,251,246),(t-0.39)*1.17)
    let rim = pow(1-nz,3)
    cream += RGB(64,78,75)*rim
    let shine = bell((nx+0.31)/0.19)*bell((ny-0.48)/0.12)
    let strip = bell((nx-0.59)/0.09)*bell((ny-0.16)/0.36)
    cream += RGB(46,52,68)*(shine+strip*1.25)
    cream += RGB(58,65,69)*bell((d-5)/3)*sat(0.52+ny-0.4*nx)
    let roll = hypot(x,y-11) - 205 + 2*sin(atan2(y,x)*7)
    let glint = bell((roll-45)/5)*bell((x+145)/70)*sat(y/60)
    let bounce = bell((roll+41)/5)*sat((-y-70)/100)*bell((x-55)/97)
    cream = mix(cream, RGB(255,255,255),glint+0.85*bounce)
    cream += RGB(11,13,16)*bell((roll-46)/12)*sat(y/120)
    let arc = x*0.536-y*0.844-93+0.00065*(x*x+y*y)
    cream = mix(cream, RGB(255,168,46),0.45*bell(arc/46))
    return cream
}

let glaze: CGImage = {
    let n = 1216
    var bytes = [UInt8](repeating: 0, count: n*n*4)
    for j in 0..<n {
        for i in 0..<n {
            let x = (Double(i)+0.5)/2-304, y = 304-(Double(j)+0.5)/2
            let r = hypot(x,y+7)
            guard r >= 120 && r <= 286 else { continue }
            let c = shade(x,y,r)
            let k = (j*n+i)*4
            for channel in 0..<3 { bytes[k+channel] = UInt8(clamping: Int(c[channel])) }
            bytes[k+3] = 255
        }
    }
    return CGImage(width: n, height: n, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: n*4,
                   space: CGColorSpace(name: CGColorSpace.sRGB)!,
                   bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
                   provider: CGDataProvider(data: Data(bytes) as CFData)!, decode: nil,
                   shouldInterpolate: true, intent: .defaultIntent)!
}()

// Sweep a variable-radius stream, merging the hanging drops before computing
// the surface normal so the reflections flow continuously through their necks.
let syrup: CGImage = {
    let n = 1600
    typealias V = SIMD3<Double> // x, y, radius
    var field = [Double](repeating: 100, count: n*n)
    func sweep(_ curves: [[V]], blend: Double = 0) {
        var layer = [Double](repeating: 100, count: n*n)
        for c in curves {
            var a = c[0]
            for step in 1...100 {
                let t = Double(step)/100, u = 1-t
                let b = (c[0]*(u*u*u) + c[1]*(3*u*u*t)) + (c[2]*(3*u*t*t) + c[3]*(t*t*t))
                let v = b-a, inv = 1/(v.x*v.x+v.y*v.y)
                let pad = max(a.z,b.z)+blend+3
                for j in max(0,Int(800-2*(max(a.y,b.y)+pad)))...min(n-1,Int(800-2*(min(a.y,b.y)-pad))) {
                    let y = 399.75-Double(j)/2-a.y
                    for i in max(0,Int(800+2*(min(a.x,b.x)-pad)))...min(n-1,Int(800+2*(max(a.x,b.x)+pad))) {
                        let x = Double(i)/2-399.75-a.x
                        let h = sat((x*v.x+y*v.y)*inv)
                        let dx = x-h*v.x, dy = y-h*v.y
                        let d = sqrt(dx*dx+dy*dy)/(a.z+h*v.z)
                        layer[j*n+i] = min(layer[j*n+i],d)
                    }
                }
                a = b
            }
        }
        for k in field.indices where layer[k] < 3 {
            let delta = max(0,0.87-abs(layer[k]-field[k]))
            field[k] = min(field[k],layer[k]) - (blend > 0 ? delta*delta/3.48 : 0)
        }
    }
    sweep([
        [V(-189,-27,4), V(-265,-81,6), V(-364,-197,12), V(-330,-221,20)],
        [V(-330,-221,20), V(-292,-252,41), V(-198,-216,26), V(-117,-180,24)],
        [V(-117,-180,24), V(3,-125,21), V(123,-44,34), V(222,37,23)],
        [V(222,37,23), V(306,106,14), V(365,172,25), V(335,216,16)],
        [V(335,216,16), V(312,248,13), V(229,233,6), V(154,211,4)]
    ])
    sweep([[V(-252,-224,26),V(-250,-277,-2),V(-254,-289,28),V(-254,-312,25)]],blend: 24)
    sweep([[V(111,-52,21),V(110,-102,-1),V(112,-115,19),V(112,-139,18)]],blend: 24)
    // Smooth the squared profile across changes in curvature.
    for k in field.indices { field[k] = min(4,field[k]*field[k]) }
    for stride in [1,n,1,n] {
        var smooth = field
        for k in (10*n)..<(n*n-10*n) where field[k] < 2.5 {
            var sum = 0.0
            for i in -7...7 { sum += field[k+i*stride] }
            smooth[k] = sum/15
        }
        field = smooth
    }
    for k in field.indices { field[k] = sqrt(field[k]) }
    var bytes = [UInt8](repeating: 0, count: n*n*4)
    for k in field.indices where field[k] < 1.02 {
        let x = Double(k%n)/2-399.75, y = 399.75-Double(k/n)/2
        let d = field[k]
        let gx = field[k+1]-field[k-1], gy = field[k-n]-field[k+n]
        let f = d/max(0.0001,hypot(gx,gy))
        let nx = gx*f, ny = gy*f, nz = sqrt(max(0,1-d*d))
        let key = -0.50*nx+0.866*ny
        let wave = sin(0.024*x+0.012*y)
        var c = mix(RGB(161,44,2),RGB(255,146,3),0.68+0.55*key+0.19*wave)
        c += RGB(46,64,14)*bell((key-0.23)/0.39)
        c += RGB(93,106,17)*bell((key+0.68)/0.19)
        c = mix(c,RGB(110,26,1),0.82*pow(d,13))
        c += RGB(107,88,42)*bell((d-0.973)/0.022)
        let drop = max(sat((-y-274)/20), sat((-y-110)/18)*bell((x-112)/43))
        let strip = bell((key-0.58-0.08*wave)/0.094)*sat(nz*3)*(1-0.87*drop)
        c = mix(c,RGB(255,255,228),strip*(0.71+0.25*cos(x*0.03)))
        c += RGB(68,98,59)*bell((key-0.66)/0.29)
        c += RGB(111,132,94)*bell((key+0.78)/0.055)*sat(-ny)
        let spot = bell((nx+0.38)/0.14)*bell((ny-0.56)/0.16)
        c = mix(c,RGB(repeating:255),spot*1.8)
        let flash = bell((nx+0.52)/0.13)*bell((ny-0.26)/0.29)
        let caustic = bell((d-0.72)/0.13)*sat(-ny*2)
        c += RGB(105,113,50)*(drop*caustic)
        c = mix(c,RGB(255,255,243),flash*drop*1.7)
        c = mix(c,RGB(255,255,247),bell((ny-0.84)/0.06)*sat(nz*4)*0.9)
        let alpha = sat((1-d)*36+0.5)
        for channel in 0..<3 { bytes[k*4+channel] = UInt8(clamping:Int(min(255,c[channel])*alpha)) }
        bytes[k*4+3] = UInt8(255*alpha)
    }
    return CGImage(width: n, height: n, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: n*4,
                   space: CGColorSpace(name: CGColorSpace.sRGB)!,
                   bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
                   provider: CGDataProvider(data: Data(bytes) as CFData)!, decode: nil,
                   shouldInterpolate: true, intent: .defaultIntent)!
}()

let directory = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
for size in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let pixels = size * scale
        let image = NSBitmapImageRep(
            bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels,
            bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
            colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        let context = NSGraphicsContext(bitmapImageRep: image)!.cgContext
        let ratio = CGFloat(pixels) / 1024
        context.scaleBy(x: ratio, y: ratio)
        drawIcon(in: context)
        let suffix = scale == 2 ? "@2x" : ""
        let file = directory.appendingPathComponent("icon_\(size)x\(size)\(suffix).png")
        try image.representation(using: .png, properties: [:])!.write(to: file)
    }
}
