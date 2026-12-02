// transcribe-tap: writes the Mac's sound output (everything playing: a Meet call, a video) to
// stdout as raw interleaved float32 PCM, using a Core Audio process tap (macOS 14.2+). No
// virtual audio driver is needed. macOS asks once for "System Audio Recording" permission for
// the app the terminal runs under; without it the tap delivers silence, not an error.
//
// First line on stderr: `FORMAT <sample rate> <channels>`, then audio on stdout until SIGINT or
// SIGTERM, when the tap and its private aggregate device are torn down. Both are private to this
// process, so the system removes them even if it is killed outright.

import AudioToolbox
import CoreAudio
import Foundation

func fail(_ msg: String) -> Never {
    FileHandle.standardError.write("ERROR \(msg)\n".data(using: .utf8)!)
    exit(1)
}

func defaultOutputUID() -> String {
    var addr = AudioObjectPropertyAddress(
        mSelector: kAudioHardwarePropertyDefaultOutputDevice,
        mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    var dev = AudioDeviceID(0)
    var size = UInt32(MemoryLayout<AudioDeviceID>.size)
    guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size, &dev) == noErr
    else { fail("no default output device") }
    addr.mSelector = kAudioDevicePropertyDeviceUID
    var uid: Unmanaged<CFString>?
    size = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
    guard AudioObjectGetPropertyData(dev, &addr, 0, nil, &size, &uid) == noErr, let u = uid
    else { fail("no output device UID") }
    return u.takeRetainedValue() as String
}

let desc = CATapDescription(stereoGlobalTapButExcludeProcesses: [])
desc.uuid = UUID()
desc.muteBehavior = .unmuted
desc.isPrivate = true
desc.name = "transcribe-tap"

var tapID = AudioObjectID(kAudioObjectUnknown)
var err = AudioHardwareCreateProcessTap(desc, &tapID)
guard err == noErr else { fail("could not create the audio tap (\(err))") }

var fmtAddr = AudioObjectPropertyAddress(
    mSelector: kAudioTapPropertyFormat, mScope: kAudioObjectPropertyScopeGlobal,
    mElement: kAudioObjectPropertyElementMain)
var asbd = AudioStreamBasicDescription()
var asbdSize = UInt32(MemoryLayout<AudioStreamBasicDescription>.size)
err = AudioObjectGetPropertyData(tapID, &fmtAddr, 0, nil, &asbdSize, &asbd)
guard err == noErr else { fail("could not read the tap format (\(err))") }
let channels = Int(asbd.mChannelsPerFrame)

let outUID = defaultOutputUID()
let aggDesc: [String: Any] = [
    kAudioAggregateDeviceNameKey: "transcribe-tap",
    kAudioAggregateDeviceUIDKey: UUID().uuidString,
    kAudioAggregateDeviceMainSubDeviceKey: outUID,
    kAudioAggregateDeviceIsPrivateKey: true,
    kAudioAggregateDeviceIsStackedKey: false,
    kAudioAggregateDeviceTapAutoStartKey: true,
    kAudioAggregateDeviceSubDeviceListKey: [[kAudioSubDeviceUIDKey: outUID]],
    kAudioAggregateDeviceTapListKey: [
        [kAudioSubTapDriftCompensationKey: true, kAudioSubTapUIDKey: desc.uuid.uuidString]
    ],
]
var aggID = AudioObjectID(kAudioObjectUnknown)
err = AudioHardwareCreateAggregateDevice(aggDesc as CFDictionary, &aggID)
guard err == noErr else { fail("could not create the capture device (\(err))") }

let nonInterleaved = (asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0
var scratch = [Float](repeating: 0, count: 0)
var procID: AudioDeviceIOProcID?
func teardown() {
    if let proc = procID {
        AudioDeviceStop(aggID, proc)
        AudioDeviceDestroyIOProcID(aggID, proc)
    }
    AudioHardwareDestroyAggregateDevice(aggID)
    AudioHardwareDestroyProcessTap(tapID)
    exit(0)
}

// Whoever reads stdout (ffmpeg) is gone: stop, as for a signal.
func emit(_ p: UnsafeRawPointer?, _ n: Int) {
    guard let p = p, n > 0 else { return }
    var off = 0
    while off < n {
        let w = write(1, p + off, n - off)
        if w < 0 { if errno == EINTR { continue }; DispatchQueue.main.async { teardown() }; return }
        off += w
    }
}

err = AudioDeviceCreateIOProcIDWithBlock(&procID, aggID, nil) { _, input, _, _, _ in
    let abl = UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: input))
    if nonInterleaved && abl.count > 1 {
        // One buffer per channel: interleave them for ffmpeg's f32le.
        let frames = Int(abl[0].mDataByteSize) / MemoryLayout<Float>.size
        if scratch.count < frames * abl.count { scratch = [Float](repeating: 0, count: frames * abl.count) }
        for (c, buf) in abl.enumerated() {
            guard let d = buf.mData?.assumingMemoryBound(to: Float.self) else { continue }
            for i in 0..<frames { scratch[i * abl.count + c] = d[i] }
        }
        scratch.withUnsafeBytes { p in emit(p.baseAddress, frames * abl.count * 4) }
    } else {
        for buf in abl { if let d = buf.mData { emit(d, Int(buf.mDataByteSize)) } }
    }
}
guard err == noErr, let proc = procID else { fail("could not attach to the capture device (\(err))") }

signal(SIGINT, SIG_IGN)
signal(SIGTERM, SIG_IGN)
signal(SIGPIPE, SIG_IGN)
let sources = [SIGINT, SIGTERM].map { sig -> DispatchSourceSignal in
    let s = DispatchSource.makeSignalSource(signal: sig, queue: .main)
    s.setEventHandler { teardown() }
    s.resume()
    return s
}

err = AudioDeviceStart(aggID, proc)
guard err == noErr else { fail("could not start capturing (\(err))") }
FileHandle.standardError.write("FORMAT \(Int(asbd.mSampleRate)) \(channels)\n".data(using: .utf8)!)
withExtendedLifetime(sources) { dispatchMain() }
