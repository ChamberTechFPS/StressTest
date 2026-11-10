// Sensor helper for ChamberTech Stress Test.
//
// Prints one JSON line per second with temperatures, clocks, power and fan data read through
// LibreHardwareMonitorLib (MPL-2.0). The main app reads the lines from stdout. Exits when stdin
// closes, so it can never outlive the app.
//
// Kept to C# 5 so the compiler that ships inside every Windows (.NET Framework csc.exe) builds it.
//
// CPU temperature, per-core clocks, power and voltage need the PawnIO driver. Without it the
// GPU sensors still work, and the CPU clock falls back to the Windows performance counter.

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.Management;
using System.Text;
using System.Threading;
using LibreHardwareMonitor.Hardware;
using Microsoft.Win32;

static class Program
{
    static string Num(float? v)
    {
        if (!v.HasValue || float.IsNaN(v.Value) || float.IsInfinity(v.Value)) return "null";
        return v.Value.ToString("0.###", CultureInfo.InvariantCulture);
    }

    static string Str(string s)
    {
        if (string.IsNullOrWhiteSpace(s)) return "null";
        StringBuilder b = new StringBuilder("\"");
        foreach (char c in s.Trim())
        {
            if (c == '"' || c == '\\') b.Append('\\').Append(c);
            else if (c >= ' ') b.Append(c);
        }
        return b.Append('"').ToString();
    }

    static bool PawnIoInstalled()
    {
        try
        {
            using (RegistryKey root = RegistryKey.OpenBaseKey(RegistryHive.LocalMachine, RegistryView.Registry64))
            using (RegistryKey key = root.OpenSubKey(@"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO"))
                return key != null;
        }
        catch { return false; }
    }

    // "2 x 16 GB @ 6000 MHz"
    static string Ram()
    {
        try
        {
            int sticks = 0; ulong bytes = 0; uint speed = 0;
            using (ManagementObjectSearcher s = new ManagementObjectSearcher("SELECT Capacity, ConfiguredClockSpeed, Speed FROM Win32_PhysicalMemory"))
                foreach (ManagementBaseObject m in s.Get())
                {
                    sticks++;
                    bytes += Convert.ToUInt64(m["Capacity"]);
                    object sp = m["ConfiguredClockSpeed"] ?? m["Speed"];
                    if (sp != null) speed = Math.Max(speed, Convert.ToUInt32(sp));
                }
            if (sticks == 0) return null;
            string each = sticks > 1 ? sticks + " x " + (bytes / (ulong)sticks >> 30) + " GB" : (bytes >> 30) + " GB";
            return speed > 0 ? each + " @ " + speed + " MHz" : each;
        }
        catch { return null; }
    }

    static string Board()
    {
        try
        {
            using (ManagementObjectSearcher s = new ManagementObjectSearcher("SELECT Manufacturer, Product FROM Win32_BaseBoard"))
                foreach (ManagementBaseObject m in s.Get())
                    return (m["Manufacturer"] + " " + m["Product"]).Trim();
        }
        catch { }
        return null;
    }

    static float BaseMhz()
    {
        try
        {
            object v = Registry.GetValue(@"HKEY_LOCAL_MACHINE\HARDWARE\DESCRIPTION\System\CentralProcessor\0", "~MHz", null);
            return v == null ? 0 : Convert.ToSingle(v);
        }
        catch { return 0; }
    }

    static void UpdateAll(IHardware hw)
    {
        hw.Update();
        foreach (IHardware sub in hw.SubHardware) UpdateAll(sub);
    }

    static float? Max(float? a, float? b)
    {
        if (!a.HasValue) return b;
        if (!b.HasValue) return a;
        return Math.Max(a.Value, b.Value);
    }

    static int Main(string[] args)
    {
        // --once: print a single reading and exit (used by the build to check the helper works).
        bool once = args.Length > 0 && args[0] == "--once";
        int pass = 0;
        if (!once)
        {
            // Parent gone -> stdin closes -> exit.
            Thread watch = new Thread(delegate ()
            {
                try { while (Console.In.Read() != -1) { } } catch { }
                Environment.Exit(0);
            });
            watch.IsBackground = true;
            watch.Start();
        }

        string ram = Ram(), board = Board();
        float baseMhz = BaseMhz();
        bool pawnio = PawnIoInstalled();

        PerformanceCounter perf = null;
        try { perf = new PerformanceCounter("Processor Information", "% Processor Performance", "_Total"); perf.NextValue(); }
        catch { perf = null; }

        Computer pc = null;
        string openError = null;
        try
        {
            pc = new Computer();
            pc.IsCpuEnabled = true;
            pc.IsGpuEnabled = true;
            pc.Open();
        }
        catch (Exception e) { pc = null; openError = e.GetType().Name + ": " + e.Message; }

        while (true)
        {
            float? cpuTemp = null, cpuTempAny = null, clockSum = null, clockMax = null, cpuPower = null, vcore = null, cpuLoad = null;
            float? gpuTemp = null, gpuHot = null, gpuClock = null, gpuPower = null, gpuFan = null, gpuLoad = null;
            int clocks = 0;
            string cpuName = null, gpuName = null;
            IHardware gpu = null;

            if (pc != null)
            {
                try
                {
                    foreach (IHardware hw in pc.Hardware)
                    {
                        string type = hw.HardwareType.ToString();
                        if (type == "Cpu")
                        {
                            UpdateAll(hw);
                            cpuName = hw.Name;
                            foreach (ISensor s in hw.Sensors)
                            {
                                if (!s.Value.HasValue) continue;
                                string st = s.SensorType.ToString(), n = s.Name;
                                float v = s.Value.Value;
                                // Without the PawnIO driver these sensors exist but read 0. That is "unknown", not zero.
                                if (v <= 0 && st != "Load") continue;
                                if (st == "Temperature" && n.IndexOf("Distance", StringComparison.OrdinalIgnoreCase) < 0)
                                {
                                    cpuTempAny = Max(cpuTempAny, v);
                                    if (n.Contains("Package") || n.Contains("Tctl")) cpuTemp = Max(cpuTemp, v);
                                }
                                else if (st == "Clock" && n.IndexOf("Bus", StringComparison.OrdinalIgnoreCase) < 0)
                                {
                                    clockSum = (clockSum ?? 0) + v; clocks++;
                                    clockMax = Max(clockMax, v);
                                }
                                else if (st == "Power" && n.Contains("Package")) cpuPower = v;
                                else if (st == "Voltage" && !n.Contains("#") && n.Contains("Core") && !vcore.HasValue) vcore = v;
                                else if (st == "Load" && n.Contains("Total")) cpuLoad = v;
                            }
                        }
                        // Prefer a discrete card over integrated graphics.
                        else if (type.StartsWith("Gpu") && (gpu == null || (gpu.HardwareType.ToString() == "GpuIntel" && type != "GpuIntel")))
                            gpu = hw;
                    }
                    if (gpu != null)
                    {
                        UpdateAll(gpu);
                        gpuName = gpu.Name;
                        foreach (ISensor s in gpu.Sensors)
                        {
                            if (!s.Value.HasValue) continue;
                            string st = s.SensorType.ToString(), n = s.Name;
                            float v = s.Value.Value;
                            if (st == "Temperature" && n.Contains("Hot")) gpuHot = v;
                            else if (st == "Temperature" && n == "GPU Core") gpuTemp = v;
                            else if (st == "Clock" && n == "GPU Core") gpuClock = v;
                            else if (st == "Power" && (n.Contains("Package") || !gpuPower.HasValue)) gpuPower = v;
                            else if (st == "Control" && !gpuFan.HasValue) gpuFan = v;
                            else if (st == "Load" && n == "GPU Core") gpuLoad = v;
                        }
                    }
                }
                catch (Exception e) { openError = e.GetType().Name + ": " + e.Message; }
            }

            // Loads and counters need two samples before they mean anything.
            if (once && pass++ == 0) { Thread.Sleep(1000); continue; }

            float? clockAvg = clocks > 0 ? clockSum / clocks : null;
            bool estimated = false;
            if (!clockAvg.HasValue && perf != null && baseMhz > 0)
            {
                try { clockAvg = perf.NextValue() / 100f * baseMhz; clockMax = null; estimated = true; } catch { }
            }

            StringBuilder o = new StringBuilder("{");
            o.Append("\"pawnio\":").Append(pawnio ? "true" : "false");
            o.Append(",\"clock_estimated\":").Append(estimated ? "true" : "false");
            o.Append(",\"cpu_name\":").Append(Str(cpuName));
            o.Append(",\"cpu_temp\":").Append(Num(cpuTemp ?? cpuTempAny));
            o.Append(",\"cpu_clock\":").Append(Num(clockAvg));
            o.Append(",\"cpu_clock_max\":").Append(Num(clockMax));
            o.Append(",\"cpu_power\":").Append(Num(cpuPower));
            o.Append(",\"cpu_vcore\":").Append(Num(vcore));
            o.Append(",\"cpu_load\":").Append(Num(cpuLoad));
            o.Append(",\"gpu_name\":").Append(Str(gpuName));
            o.Append(",\"gpu_temp\":").Append(Num(gpuTemp));
            o.Append(",\"gpu_hot\":").Append(Num(gpuHot));
            o.Append(",\"gpu_clock\":").Append(Num(gpuClock));
            o.Append(",\"gpu_power\":").Append(Num(gpuPower));
            o.Append(",\"gpu_fan\":").Append(Num(gpuFan));
            o.Append(",\"gpu_load\":").Append(Num(gpuLoad));
            o.Append(",\"ram\":").Append(Str(ram));
            o.Append(",\"board\":").Append(Str(board));
            o.Append(",\"error\":").Append(Str(openError));
            o.Append("}");
            Console.Out.WriteLine(o.ToString());
            Console.Out.Flush();
            if (once) return 0;
            Thread.Sleep(1000);
        }
    }
}
