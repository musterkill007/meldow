// Throwaway: card <width> <height> <file> writes a short film of a test card in H.264, as a real source encodes it.
import AppKit
import VideoToolbox

let words = CommandLine.arguments
let width = Int(words[1])!, height = Int(words[2])!
let count = 60
let start = Data([0, 0, 0, 1])
var film = Data()
var pictures = 0

func check(_ status: OSStatus, _ what: String) {
    if status != noErr {
        print("\(what): \(status)")
        exit(1)
    }
}

/// A magenta edge of 16 pixels, a cyan block in the middle ninth, and a white square that moves.
func paint(_ n: Int) -> CVPixelBuffer {
    var made: CVPixelBuffer?
    check(CVPixelBufferCreate(nil, width, height, kCVPixelFormatType_32BGRA,
                              [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary] as CFDictionary, &made), "buffer")
    let buffer = made!
    CVPixelBufferLockBaseAddress(buffer, [])
    defer { CVPixelBufferUnlockBaseAddress(buffer, []) }
    let context = CGContext(data: CVPixelBufferGetBaseAddress(buffer), width: width, height: height, bitsPerComponent: 8,
                            bytesPerRow: CVPixelBufferGetBytesPerRow(buffer), space: CGColorSpace(name: CGColorSpace.sRGB)!,
                            bitmapInfo: CGImageAlphaInfo.noneSkipFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)!
    let all = CGRect(x: 0, y: 0, width: width, height: height)
    context.setFillColor(CGColor(srgbRed: 1, green: 0, blue: 1, alpha: 1))
    context.fill(all)
    context.setFillColor(CGColor(srgbRed: 0.16, green: 0.17, blue: 0.2, alpha: 1))
    context.fill(all.insetBy(dx: 16, dy: 16))
    let middle = CGRect(x: width / 3, y: height / 3, width: width / 3, height: height / 3)
    context.setFillColor(CGColor(srgbRed: 0, green: 1, blue: 1, alpha: 1))
    context.fill(middle)
    context.setFillColor(CGColor(srgbRed: 1, green: 1, blue: 1, alpha: 1))
    context.fill(CGRect(x: 60 + (width - 160) * n / count, y: 60, width: 40, height: 40))
    NSGraphicsContext.current = NSGraphicsContext(cgContext: context, flipped: false)
    NSAttributedString(string: "\(width) × \(height)", attributes: [.font: NSFont.boldSystemFont(ofSize: 44), .foregroundColor: NSColor.black])
        .draw(at: NSPoint(x: middle.minX + 24, y: middle.midY - 26))
    NSGraphicsContext.current = nil
    return buffer
}

/// One picture, begun as the splitter of the trial expects it.
func add(_ sample: CMSampleBuffer) {
    var unit = start + Data([9, 0x10])
    let about = (CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[CFString: Any]])?.first
    let key = !(about?[kCMSampleAttachmentKey_NotSync] as? Bool ?? false)
    if key, let format = CMSampleBufferGetFormatDescription(sample) {
        for index in 0..<2 {
            var bytes: UnsafePointer<UInt8>?
            var size = 0
            check(CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, parameterSetIndex: index, parameterSetPointerOut: &bytes,
                parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil), "parameters")
            unit += start + Data(bytes: bytes!, count: size)
        }
    }
    guard let block = CMSampleBufferGetDataBuffer(sample) else { return }
    let length = CMBlockBufferGetDataLength(block)
    var data = [UInt8](repeating: 0, count: length)
    check(CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: length, destination: &data), "data")
    var at = 0
    while at + 4 < length {
        let size = Int(data[at]) << 24 | Int(data[at + 1]) << 16 | Int(data[at + 2]) << 8 | Int(data[at + 3])
        let kind = data[at + 4] & 31
        if kind == 1 || kind == 5 { unit += start + Data(data[(at + 4)..<(at + 4 + size)]) }
        at += 4 + size
    }
    film += unit
    pictures += 1
}

var made: VTCompressionSession?
check(VTCompressionSessionCreate(allocator: nil, width: Int32(width), height: Int32(height), codecType: kCMVideoCodecType_H264,
    encoderSpecification: nil, imageBufferAttributes: nil, compressedDataAllocator: nil, outputCallback: nil, refcon: nil,
    compressionSessionOut: &made), "encoder")
let session = made!
let wanted: [(CFString, CFTypeRef)] = [
    (kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel),
    (kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse),
    (kVTCompressionPropertyKey_MaxKeyFrameInterval, count as CFNumber),
    (kVTCompressionPropertyKey_AverageBitRate, 12_000_000 as CFNumber),
    (kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2),
    (kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2),
    (kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2),
]
for (name, value) in wanted {
    let status = VTSessionSetProperty(session, key: name, value: value)
    if status != noErr { print("\(name): \(status)") }
}
let order = DispatchQueue(label: "film")
for n in 0..<count {
    let time = CMTime(value: CMTimeValue(n), timescale: 30)
    let status = VTCompressionSessionEncodeFrame(session, imageBuffer: paint(n), presentationTimeStamp: time, duration: .invalid,
                                                 frameProperties: nil, infoFlagsOut: nil) { status, _, sample in
        guard status == noErr, let sample else {
            print("a picture is missing: \(status)")
            return
        }
        order.sync { add(sample) }
    }
    check(status, "picture \(n)")
}
check(VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid), "end")
try! film.write(to: URL(fileURLWithPath: words[3]))
print("\(pictures) encoded, \(film.count) bytes")
