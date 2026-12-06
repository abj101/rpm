// rpm's hardware process: LibreHardwareMonitor behind a line protocol on stdin and stdout.
//
// rpm sends one command per line, fields split by tabs: "read", "set <id> <percent>", "auto <id>", "beat",
// and "list", every sensor for a bug report.
// Each reply is zero or more data lines, then "ok" or "err <message>". Data lines of "read":
//   T <id> <name> <celsius>            temperature; "cpu", "gpu0", "gpu1"..., "vrm", else LHM's id
//   F <id> <name> <rpm> <mode> <duty>  fan with a control; mode is F(irmware) or S(oftware)
//   W cpu|gpu <watts>                  package power
//   N cpu|gpu <model>                  for rpm's temperature limits
//   P <problem>                        something missing, for the user
// Empty fields mean "unavailable". Every fan goes back to the firmware when rpm closes the pipe, dies,
// or says nothing for 3 s while it holds a fan.

using System;
using System.Collections.Generic;
using System.Globalization;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using LibreHardwareMonitor.Hardware;
using LibreHardwareMonitor.PawnIo;
using Microsoft.Win32;

static class Program
{
    // Counted in ticks, not by a clock, so that a sleeping PC does not look like a hung rpm.
    const int SilentTicks = 6;
    const int TickMs = 500;

    static readonly object Lock = new();
    static readonly Computer Pc = new()
    {
        IsCpuEnabled = true,
        IsGpuEnabled = true,
        IsMotherboardEnabled = true,
        IsControllerEnabled = true,
    };
    static readonly Dictionary<string, IControl> Controls = new();
    static readonly Dictionary<string, float> Taken = new();
    static int _silent;
    static bool _rescued;

    static int Main()
    {
        CultureInfo.DefaultThreadCurrentCulture = Thread.CurrentThread.CurrentCulture = CultureInfo.InvariantCulture;
        AppDomain.CurrentDomain.UnhandledException += (_, _) => GiveBack();
        var output = new System.IO.StreamWriter(Console.OpenStandardOutput(), new UTF8Encoding(false)) { NewLine = "\n" };
        var input = new System.IO.StreamReader(Console.OpenStandardInput(), new UTF8Encoding(false));
        try
        {
            Pc.Open();
            // The firmware may take a fan back while the PC sleeps; LHM only writes on a change.
            SystemEvents.PowerModeChanged += (_, e) =>
            {
                if (e.Mode == PowerModes.Resume)
                    lock (Lock)
                        foreach (var t in Taken)
                        {
                            Controls[t.Key].SetDefault();
                            Controls[t.Key].SetSoftware(t.Value);
                        }
            };
            new Thread(Watch) { IsBackground = true }.Start();
            string line;
            while ((line = input.ReadLine()) != null)
            {
                var reply = new StringBuilder();
                lock (Lock)
                {
                    _silent = 0;
                    try { Run(line.Split('\t'), reply); reply.Append("ok\n"); }
                    catch (Exception e) { reply.Append("err ").Append(e.Message.Replace('\n', ' ')).Append('\n'); }
                }
                output.Write(reply);
                output.Flush();
            }
        }
        finally
        {
            GiveBack();
            Pc.Close();
        }
        return 0;
    }

    static void Watch()
    {
        while (true)
        {
            Thread.Sleep(TickMs);
            lock (Lock)
                if (Taken.Count > 0 && ++_silent >= SilentTicks)
                {
                    GiveBack();
                    _rescued = true;
                }
        }
    }

    static void GiveBack()
    {
        lock (Lock)
        {
            foreach (var id in Taken.Keys) Controls[id].SetDefault();
            Taken.Clear();
        }
    }

    static void Run(string[] cmd, StringBuilder o)
    {
        string id = cmd.Length > 1 ? cmd[1] : null;
        switch ((cmd[0], cmd.Length))
        {
            case ("read", 1):
                Read(o);
                break;
            case ("set", 3):
                var c = Control(id);
                var v = float.Parse(cmd[2]);
                if (v < c.MinSoftwareValue || v > c.MaxSoftwareValue) throw new Exception($"{id} does not take {cmd[2]}%");
                c.SetSoftware(v);
                Taken[id] = v;
                break;
            case ("list", 1):
                foreach (var h in All(Pc.Hardware))
                {
                    h.Update();
                    foreach (var x in h.Sensors) o.Append($"{h.Name}\t{x.Identifier}\t{x.SensorType}\t{x.Name}\t{F(x.Value)}\n");
                }
                break;
            case ("auto", 2):
                Control(id).SetDefault();
                Taken.Remove(id);
                break;
            case ("beat", 1):
                if (_rescued)
                {
                    _rescued = false;
                    throw new Exception("rpm was silent, so every fan went back to the firmware");
                }
                break;
            default:
                throw new Exception("unknown command " + string.Join(" ", cmd));
        }
    }

    static IControl Control(string id)
    {
        if (!Controls.ContainsKey(id)) Read(new StringBuilder());
        return Controls.TryGetValue(id, out var c) ? c : throw new Exception("no fan called " + id);
    }

    static string F(float? v) => v is { } x && !float.IsNaN(x) ? x.ToString("0.##") : "";

    static IEnumerable<IHardware> All(IEnumerable<IHardware> hw) => hw.SelectMany(h => new[] { h }.Concat(All(h.SubHardware)));

    static ISensor Find(IHardware h, SensorType type, params string[] names) =>
        names.Select(n => h.Sensors.FirstOrDefault(s => s.SensorType == type && s.Name == n)).FirstOrDefault(s => s != null);

    static void Read(StringBuilder o)
    {
        if (!PawnIo.IsInstalled) o.Append("P\tPawnIO is not installed, so CPU and motherboard sensors are missing (pawnio.eu)\n");
        int gpus = 0;
        bool vrm = false, gpuWatts = false;
        foreach (var h in All(Pc.Hardware))
        {
            h.Update();
            switch (h.HardwareType)
            {
                case HardwareType.Cpu:
                    o.Append($"N\tcpu\t{h.Name}\n");
                    var cpu = Find(h, SensorType.Temperature, "Core (Tctl/Tdie)", "CPU Package", "Core (Tctl)", "Core Max");
                    o.Append($"T\tcpu\tCPU\t{F(cpu?.Value)}\n");
                    var w = Find(h, SensorType.Power, "Package", "CPU Package");
                    if (w != null) o.Append($"W\tcpu\t{F(w.Value)}\n");
                    break;
                case HardwareType.GpuNvidia or HardwareType.GpuAmd or HardwareType.GpuIntel:
                    var core = Find(h, SensorType.Temperature, "GPU Core", "GPU Temperature");
                    if (core == null) break;
                    if (gpus == 0) o.Append($"N\tgpu\t{h.Name}\n");
                    o.Append($"T\tgpu{gpus++}\t{h.Name}\t{F(core.Value)}\n");
                    var p = Find(h, SensorType.Power, "GPU Package", "GPU Power", "GPU Core", "GPU Board Power")?.Value;
                    if (p == null && h.HardwareType == HardwareType.GpuNvidia && !gpuWatts) p = NvmlSamples.Watts();
                    if (p != null && !gpuWatts)
                    {
                        o.Append($"W\tgpu\t{F(p)}\n");
                        gpuWatts = true;
                    }
                    break;
            }
            if (h.HardwareType is HardwareType.SuperIO or HardwareType.EmbeddedController)
                foreach (var s in h.Sensors.Where(s => s.SensorType == SensorType.Temperature))
                {
                    var id = !vrm && s.Name.Contains("VRM") ? "vrm" : s.Identifier.ToString();
                    vrm |= id == "vrm";
                    o.Append($"T\t{id}\t{s.Name}\t{F(s.Value)}\n");
                }
            foreach (var s in h.Sensors.Where(s => s.SensorType == SensorType.Control && s.Control != null))
            {
                var c = s.Control;
                var id = s.Identifier.ToString();
                Controls[id] = c;
                var fan = h.Sensors.FirstOrDefault(f => f.SensorType == SensorType.Fan && f.Index == s.Index);
                var mode = c.ControlMode switch { ControlMode.Software => "S", _ => "F" };
                var duty = c.ControlMode == ControlMode.Software ? F(c.SoftwareValue) : "";
                o.Append($"F\t{id}\t{fan?.Name ?? s.Name}\t{F(fan?.Value)}\t{mode}\t{duty}\n");
            }
        }
    }
}

/// Some drivers report NVIDIA power only as samples (seen with 610.88 and an RTX 4060), which LHM does
/// not read. The first NVIDIA card's power over the last second, or null.
static class NvmlSamples
{
    [DllImport("nvml.dll")] static extern int nvmlInit_v2();
    [DllImport("nvml.dll")] static extern int nvmlDeviceGetHandleByIndex_v2(uint index, out IntPtr device);
    [DllImport("nvml.dll")] static extern int nvmlDeviceGetSamples(IntPtr device, int type, ulong since, out int kind, ref uint count, [Out] Sample[] samples);

    // nvmlSample_t; power is an unsigned int in the first half of the value union.
    struct Sample { public ulong Time; public ulong Value; }

    static IntPtr _gpu;

    public static float? Watts()
    {
        try
        {
            if (_gpu == IntPtr.Zero && (nvmlInit_v2() != 0 || nvmlDeviceGetHandleByIndex_v2(0, out _gpu) != 0)) return null;
            var since = (ulong)DateTimeOffset.UtcNow.AddSeconds(-1).ToUnixTimeMilliseconds() * 1000;
            var buf = new Sample[120];
            uint n = (uint)buf.Length;
            if (nvmlDeviceGetSamples(_gpu, 0, since, out _, ref n, buf) != 0 || n == 0) return null;
            return (float)buf.Take((int)n).Average(x => (uint)x.Value) / 1000f;
        }
        catch (Exception) { return null; }
    }
}
