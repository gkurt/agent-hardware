// Scans one page on macOS through ImageCaptureCore, as Image Capture and Preview do, and
// prints JSON: the files the scanner wrote, and an error if it failed. JavaScript for
// Automation (osascript -l JavaScript) runs it, so the probe needs nothing macOS lacks.
//
//   osascript -l JavaScript scan.js NAME platen|feeder DPI OUTDIR
//
// The scanner is the first ImageCaptureCore lists, locally or through Bonjour, whose name has
// NAME in it. A feeder scan takes every page the feeder holds.
/* oxlint-disable no-unused-expressions -- JXA calls an Objective-C method that takes no arguments when it is read as a property (`browser.start`). */
ObjC.import('Foundation');
ObjC.import('ImageCaptureCore');

// ImageCaptureCore's enums (ICDevice.h, ICScannerFunctionalUnits.h).
const FLATBED = 0;
const FEEDER = 3;
const TYPE_SCANNER = 0x2;
const LOCATION_LOCAL = 0x100;
const LOCATION_BONJOUR = 0x400;
const PIXELS_RGB = 2;
const FILE_BASED = 0;

// oxlint-disable-next-line no-unused-vars -- osascript calls run(argv).
function run(argv) {
  const [want, source, dpi, outDir] = argv;
  const wanted = source === 'feeder' ? FEEDER : FLATBED;
  /** @type {{ scanner: object | null, files: string[], done: boolean, error: string | null, seen: string[] }} */
  const state = { scanner: null, files: [], done: false, error: null, seen: [] };
  // Each callback in a try: an exception in one would otherwise vanish, and the scan wait
  // for nothing until it timed out.
  const method = (types, body) => ({
    types,
    implementation: (...args) => {
      try {
        body(...args);
      } catch (e) {
        state.error = String(e);
        state.done = true;
      }
    },
  });
  ObjC.registerSubclass({
    name: 'AgentHardwareProbeScan',
    methods: {
      'deviceBrowser:didAddDevice:moreComing:': method(['void', ['id', 'id', 'bool']], (_, device) => {
        const name = ObjC.unwrap(device.name);
        state.seen.push(name);
        if (state.scanner !== null || !name.includes(want)) return;
        state.scanner = device;
        device.delegate = $.probeDelegate;
        device.requestOpenSession;
      }),
      'deviceBrowser:didRemoveDevice:moreGoing:': method(['void', ['id', 'id', 'bool']], () => {}),
      'didRemoveDevice:': method(['void', ['id']], () => {}),
      'device:didOpenSessionWithError:': method(['void', ['id', 'id']], (device, error) => {
        if (!error.isNil()) throw new Error('opening the scanner: ' + ObjC.unwrap(error.description));
        device.requestSelectFunctionalUnit(wanted);
      }),
      'device:didCloseSessionWithError:': method(['void', ['id', 'id']], () => {
        state.done = true;
      }),
      'scannerDevice:didSelectFunctionalUnit:error:': method(['void', ['id', 'id', 'id']], (scanner, unit, error) => {
        // The first selection, made while the session opens, fails; the scanner then
        // selects its default unit, and the one wanted is asked for again.
        if (!error.isNil()) return;
        if (Number(unit.type) !== wanted) {
          scanner.requestSelectFunctionalUnit(wanted);
          return;
        }
        unit.resolution = Number(dpi);
        unit.pixelDataType = PIXELS_RGB;
        unit.bitDepth = 8;
        if (wanted === FLATBED) {
          const size = unit.physicalSize;
          unit.scanArea = $.NSMakeRect(0, 0, size.width, size.height);
        }
        scanner.transferMode = FILE_BASED;
        scanner.downloadsDirectory = $.NSURL.fileURLWithPath(outDir);
        scanner.documentName = 'page';
        // Lossless, so the probe reads the colours the scanner sent.
        scanner.documentUTI = 'public.png';
        scanner.requestScan;
      }),
      'scannerDevice:didScanToURL:': method(['void', ['id', 'id']], (_, url) => {
        state.files.push(ObjC.unwrap(url.path));
      }),
      'scannerDevice:didCompleteScanWithError:': method(['void', ['id', 'id']], (scanner, error) => {
        if (!error.isNil()) state.error = 'scanning: ' + ObjC.unwrap(error.description);
        scanner.requestCloseSession;
      }),
    },
  });
  $.probeDelegate = $.AgentHardwareProbeScan.alloc.init;
  const browser = $.ICDeviceBrowser.alloc.init;
  browser.delegate = $.probeDelegate;
  browser.browsedDeviceTypeMask = TYPE_SCANNER | LOCATION_LOCAL | LOCATION_BONJOUR;
  browser.start;
  const until = Date.now() + 60000;
  while (!state.done && Date.now() < until) $.NSRunLoop.currentRunLoop.runUntilDate($.NSDate.dateWithTimeIntervalSinceNow(0.1));

  browser.stop;
  if (state.done || state.error !== null) return JSON.stringify({ files: state.files, error: state.error });
  const why =
    state.scanner !== null
      ? 'the scan did not finish in 60 s'
      : `ImageCaptureCore lists no scanner named like ${JSON.stringify(want)}; it lists ${JSON.stringify(state.seen)}`;
  return JSON.stringify({ files: state.files, error: why });
}
