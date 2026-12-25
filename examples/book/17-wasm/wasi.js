// What a program built by `rhom build` asks of the system it runs on, for a
// web page: WASI's functions (wasi_snapshot_preview1), as far as Rhom's
// runtime calls them.
//
//     import { run } from "./wasi.js"
//     let result = await run("julia.wasm", { args: ["-0.8", "0.156"], out: text => ... })
//
// The program's files are kept in memory: `files` goes in, and the result
// has the files as the program left them.

const OK = 0, BADF = 8, EXIST = 20, INVAL = 28, NOENT = 44, NOSYS = 52

/// What `proc_exit` throws, to leave the program from wherever it is.
class Exit {
    constructor(status) { this.status = status }
}

/// Run the wasm program at `url`. Gives `{ status, files }`: status 0 if
/// the program ended well, and `files`, a Map from a name to a Uint8Array.
///
///   args   the words of the command line, after the program's name
///   files  the files the program can read: a Map or an object, name to
///          Uint8Array or text
///   out    called with what the program prints
///   err    called with what it writes to standard error: an error's report
export async function run(url, { args = [], files = {}, out = console.log, err = console.error } = {}) {
    const encoder = new TextEncoder()
    const disk = new Map()
    for (const [name, data] of files instanceof Map ? files : Object.entries(files)) {
        disk.set(name, typeof data === "string" ? encoder.encode(data) : data)
    }
    const argv = ["program", ...args.map(String)].map(a => encoder.encode(a + "\0"))
    // Descriptors 0, 1 and 2 are input, output and errors; 3 is the directory.
    const open = new Map()
    let next = 4
    const streams = { 1: [out, new TextDecoder()], 2: [err, new TextDecoder()] }

    let memory
    const view = () => new DataView(memory.buffer)
    const bytes = (at, length) => new Uint8Array(memory.buffer, at, length)
    const text = (at, length) => new TextDecoder().decode(bytes(at, length))
    /// A path as the program wrote it, as a name on the disk.
    const named = (at, length) => text(at, length).replace(/^(\.?\/)+/, "")
    /// The pieces of memory a read or a write names: (address, length) pairs.
    const pieces = (at, count) => Array.from({ length: count }, (_, i) =>
        bytes(view().getUint32(at + 8 * i, true), view().getUint32(at + 8 * i + 4, true)))
    const stat = (at, kind, size) => {
        bytes(at, 64).fill(0)
        view().setUint8(at + 16, kind)          // 2 a terminal, 3 a directory, 4 a file
        view().setBigUint64(at + 24, 1n, true)
        view().setBigUint64(at + 32, BigInt(size), true)
        return OK
    }

    const wasi = {
        args_sizes_get(count, size) {
            view().setUint32(count, argv.length, true)
            view().setUint32(size, argv.reduce((n, a) => n + a.length, 0), true)
            return OK
        },
        args_get(pointers, buffer) {
            for (const arg of argv) {
                view().setUint32(pointers, buffer, true)
                bytes(buffer, arg.length).set(arg)
                pointers += 4
                buffer += arg.length
            }
            return OK
        },
        environ_sizes_get(count, size) {
            view().setUint32(count, 0, true)
            view().setUint32(size, 0, true)
            return OK
        },
        environ_get() { return OK },
        clock_time_get(clock, precision, result) {
            const ms = clock === 0 ? Date.now() : performance.now()
            view().setBigUint64(result, BigInt(Math.round(ms * 1e6)), true)
            return OK
        },
        random_get(at, length) {
            // The browser fills at most 65536 bytes at a time.
            for (let done = 0; done < length; done += 65536) {
                crypto.getRandomValues(bytes(at + done, Math.min(65536, length - done)))
            }
            return OK
        },
        /// `sleep`: one timer, waited for here. A page cannot sleep, so it spins.
        poll_oneoff(subscriptions, events, count, done) {
            const ms = Number(view().getBigUint64(subscriptions + 24, true)) / 1e6
            const until = performance.now() + ms
            while (performance.now() < until) { }
            bytes(events, 32).fill(0)
            view().setBigUint64(events, view().getBigUint64(subscriptions, true), true)
            view().setUint32(done, 1, true)
            return OK
        },
        proc_exit(status) { throw new Exit(status) },

        fd_prestat_get(fd, result) {
            if (fd !== 3) return BADF
            view().setUint32(result, 0, true)       // a directory
            view().setUint32(result + 4, 1, true)   // whose name has 1 byte
            return OK
        },
        fd_prestat_dir_name(fd, at, length) {
            bytes(at, length).set(encoder.encode(".").subarray(0, length))
            return OK
        },
        path_open(dir, flags, path, pathLength, how, rights, inherited, fdFlags, result) {
            const name = named(path, pathLength)
            const [create, directory, exclusive, truncate] = [1, 2, 4, 8].map(bit => (how & bit) !== 0)
            if (name === "" || name === ".") {
                open.set(next, { directory: true })
            } else {
                if (directory) return NOENT
                if (!disk.has(name) && !create) return NOENT
                if (disk.has(name) && create && exclusive) return EXIST
                if (!disk.has(name) || truncate) disk.set(name, new Uint8Array(0))
                open.set(next, { name, at: fdFlags & 1 ? disk.get(name).length : 0 })
            }
            view().setUint32(result, next++, true)
            return OK
        },
        path_filestat_get(dir, flags, path, pathLength, result) {
            const name = named(path, pathLength)
            if (name === "" || name === ".") return stat(result, 3, 0)
            return disk.has(name) ? stat(result, 4, disk.get(name).length) : NOENT
        },
        path_create_directory() { return NOSYS },
        path_rename(dir, path, pathLength, toDir, to, toLength) {
            const [from, target] = [named(path, pathLength), named(to, toLength)]
            if (!disk.has(from)) return NOENT
            disk.set(target, disk.get(from))
            disk.delete(from)
            return OK
        },
        fd_filestat_get(fd, result) {
            if (fd < 3) return stat(result, 2, 0)
            const file = open.get(fd)
            if (!file) return fd === 3 ? stat(result, 3, 0) : BADF
            return file.directory ? stat(result, 3, 0) : stat(result, 4, disk.get(file.name).length)
        },
        fd_write(fd, vectors, count, result) {
            let written = 0
            for (const piece of pieces(vectors, count)) {
                if (streams[fd]) {
                    const [say, decoder] = streams[fd]
                    const said = decoder.decode(piece.slice(), { stream: true })
                    if (said) say(said)
                } else {
                    const file = open.get(fd)
                    if (!file || file.directory) return BADF
                    let data = disk.get(file.name)
                    if (file.at + piece.length > data.length) {
                        const longer = new Uint8Array(file.at + piece.length)
                        longer.set(data)
                        disk.set(file.name, data = longer)
                    }
                    data.set(piece, file.at)
                    file.at += piece.length
                }
                written += piece.length
            }
            view().setUint32(result, written, true)
            return OK
        },
        fd_read(fd, vectors, count, result) {
            let read = 0
            const file = open.get(fd)
            // Nothing is typed at a page: input ends at once.
            if (fd !== 0) {
                if (!file || file.directory) return BADF
                const data = disk.get(file.name)
                for (const piece of pieces(vectors, count)) {
                    const part = data.subarray(file.at, file.at + piece.length)
                    piece.set(part)
                    file.at += part.length
                    read += part.length
                }
            }
            view().setUint32(result, read, true)
            return OK
        },
        fd_seek(fd, offset, whence, result) {
            const file = open.get(fd)
            if (!file || file.directory) return BADF
            const from = [0, file.at, disk.get(file.name).length][whence]
            if (from === undefined || from + Number(offset) < 0) return INVAL
            file.at = from + Number(offset)
            view().setBigUint64(result, BigInt(file.at), true)
            return OK
        },
        fd_tell(fd, result) {
            const file = open.get(fd)
            if (!file || file.directory) return BADF
            view().setBigUint64(result, BigInt(file.at), true)
            return OK
        },
        fd_close(fd) { return open.delete(fd) ? OK : BADF },
    }

    const module = await WebAssembly.compileStreaming(fetch(url))
    const instance = await WebAssembly.instantiate(module, { wasi_snapshot_preview1: wasi })
    memory = instance.exports.memory
    let status = 0
    try {
        instance.exports._start()
    } catch (stopped) {
        // Anything else is the program breaking, not ending: a stack that ran out, for one.
        if (!(stopped instanceof Exit)) throw stopped
        status = stopped.status
    }
    return { status, files: disk }
}
