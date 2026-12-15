// Lumon reads CPU and motherboard sensors through LibreHardwareMonitorLib and PawnIO.
// PawnIO requires administrator privileges (ADR 0003). A scheduled task runs this helper
// with the highest available privileges. It sends readings to the app over a named pipe.
// The helper has no console window, so nothing opens on the desktop at sign-in.
//
//   MonSensors --serve                Run the pipe server (scheduled task).
//   MonSensors --install --user NAME  Copy to Program Files and register the task (admin).
//   MonSensors --uninstall            Remove the task and installed copy (admin).
//   MonSensors --probe [--samples N] [--out FILE]  Sample and list sensor readings.

using System.Diagnostics;
using System.Globalization;
using System.IO.Pipes;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Text;
using LibreHardwareMonitor.Hardware;

const string PipeName = "monitor-app-sensors";
const string Header = "mon-sensors 1";
const string TaskName = @"monitor-app\Sensors";
const string ExeName = "MonSensors.exe";

string InstalledDir() => Path.Combine(
    Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "monitor-app", "sensors");

bool IsAdmin() => new WindowsPrincipal(WindowsIdentity.GetCurrent()).IsInRole(WindowsBuiltInRole.Administrator);

string? Option(string name)
{
    var index = Array.IndexOf(args, name);
    return index >= 0 && index + 1 < args.Length ? args[index + 1] : null;
}

// Remember fans that have spun at least once since startup. This hides unused headers
// that always read zero but keeps stopped fans visible.
var seenFans = new HashSet<string>();

var mode = args.FirstOrDefault() ?? "--probe";
try
{
    return mode switch
    {
        "--serve" => Serve(),
        "--install" => Install(Option("--user")),
        "--uninstall" => Uninstall(),
        "--probe" => Probe(int.Parse(Option("--samples") ?? "5"), Option("--out")),
        _ => Usage(),
    };
}
catch (Exception error)
{
    Console.Error.WriteLine(error.Message);
    return 1;
}

int Usage()
{
    Console.Error.WriteLine("Usage: MonSensors --serve | --install --user NAME | --uninstall | --probe");
    return 2;
}

IEnumerable<IHardware> All(IEnumerable<IHardware> hardware) =>
    hardware.SelectMany(item => new[] { item }.Concat(All(item.SubHardware)));

Computer OpenComputer()
{
    var computer = new Computer { IsCpuEnabled = true, IsMotherboardEnabled = true };
    computer.Open();
    return computer;
}

string Number(float value) => value.ToString("0.0", CultureInfo.InvariantCulture);

string Line(Computer computer)
{
    var line = new StringBuilder(Header);
    foreach (var hardware in All(computer.Hardware))
    {
        hardware.Update();
    }
    var sensors = All(computer.Hardware).SelectMany(hardware => hardware.Sensors.Select(sensor => (hardware, sensor))).ToList();
    var cpu = sensors.Where(item => item.hardware.HardwareType == HardwareType.Cpu).Select(item => item.sensor).ToList();
    var temperatures = cpu.Where(sensor => sensor.SensorType == SensorType.Temperature && sensor.Value is > 0).ToList();
    var control = temperatures.FirstOrDefault(sensor => sensor.Name is "Core (Tctl/Tdie)" or "CPU Package" or "Core (Tctl)")
                  ?? temperatures.FirstOrDefault(sensor => sensor.Name.StartsWith("Core Max", StringComparison.Ordinal));
    if (control?.Value is { } cpuC)
    {
        line.Append("\tcpu=").Append(Number(cpuC));
    }
    var ccds = temperatures
        .Where(sensor => sensor.Name.StartsWith("CCD", StringComparison.Ordinal) && char.IsDigit(sensor.Name.ElementAtOrDefault(3)))
        .OrderBy(sensor => sensor.Index)
        .Select(sensor => Number(sensor.Value!.Value))
        .ToList();
    if (ccds.Count > 0)
    {
        line.Append("\tccd=").Append(string.Join(',', ccds));
    }
    var power = cpu.FirstOrDefault(sensor => sensor.SensorType == SensorType.Power && sensor.Name is "Package" or "CPU Package");
    if (power?.Value is { } watts && watts > 0)
    {
        line.Append("\tpower=").Append(Number(watts));
    }
    var board = sensors.Where(item => item.hardware.HardwareType == HardwareType.SuperIO).Select(item => item.sensor).ToList();
    var boardC = board.FirstOrDefault(sensor => sensor.SensorType == SensorType.Temperature && sensor.Name == "Motherboard");
    if (boardC?.Value is { } boardValue && boardValue > 0)
    {
        line.Append("\tboard=").Append(Number(boardValue));
    }
    foreach (var fan in board.Where(sensor => sensor.SensorType == SensorType.Fan).OrderBy(sensor => sensor.Index))
    {
        if (fan.Value is not { } rpm || float.IsNaN(rpm))
        {
            continue;
        }
        if (rpm > 0)
        {
            seenFans.Add(fan.Name);
        }
        if (!seenFans.Contains(fan.Name))
        {
            continue;
        }
        line.Append("\tfan=").Append(fan.Name.Replace('\t', ' ').Replace('|', '/')).Append('|').Append(Number(rpm));
        var percent = board.FirstOrDefault(sensor => sensor.SensorType == SensorType.Control && sensor.Name == fan.Name)?.Value;
        if (percent is { } value && !float.IsNaN(value))
        {
            line.Append('|').Append(Number(value));
        }
    }
    return line.ToString();
}

int Serve()
{
    using var single = new Mutex(true, @"Global\monitor-app-sensors", out var first);
    if (!first)
    {
        return 0;
    }
    using var computer = new ComputerScope(OpenComputer());
    var latest = "";
    var clients = 0;
    var gate = new object();

    // Sleep unless a reader is connected.
    var sampler = new Thread(() =>
    {
        while (true)
        {
            if (Volatile.Read(ref clients) > 0)
            {
                var line = Line(computer.Value);
                lock (gate)
                {
                    latest = line;
                    Monitor.PulseAll(gate);
                }
            }
            Thread.Sleep(1000);
        }
    }) { IsBackground = true, Name = "sampler" };
    sampler.Start();

    // Signed-in users can read. Only administrators and SYSTEM have other permissions.
    var security = new PipeSecurity();
    security.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(WellKnownSidType.AuthenticatedUserSid, null),
        PipeAccessRights.Read | PipeAccessRights.Synchronize, AccessControlType.Allow));
    security.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null),
        PipeAccessRights.FullControl, AccessControlType.Allow));
    security.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(WellKnownSidType.LocalSystemSid, null),
        PipeAccessRights.FullControl, AccessControlType.Allow));
    // The server needs permission to create additional instances of the same pipe.
    security.AddAccessRule(new PipeAccessRule(WindowsIdentity.GetCurrent().User!,
        PipeAccessRights.FullControl, AccessControlType.Allow));

    while (true)
    {
        var pipe = NamedPipeServerStreamAcl.Create(PipeName, PipeDirection.Out, 8, PipeTransmissionMode.Byte,
            PipeOptions.None, 0, 4096, security);
        pipe.WaitForConnection();
        new Thread(() =>
        {
            Interlocked.Increment(ref clients);
            try
            {
                using (pipe)
                using (var writer = new StreamWriter(pipe, new UTF8Encoding(false)) { AutoFlush = true, NewLine = "\n" })
                {
                    var sent = "";
                    while (pipe.IsConnected)
                    {
                        string line;
                        lock (gate)
                        {
                            while (ReferenceEquals(latest, sent))
                            {
                                Monitor.Wait(gate, 5000);
                            }
                            line = latest;
                        }
                        if (line.Length > 0)
                        {
                            writer.WriteLine(line);
                        }
                        sent = line;
                    }
                }
            }
            catch (IOException)
            {
                // The reader disconnected.
            }
            finally
            {
                Interlocked.Decrement(ref clients);
            }
        }) { IsBackground = true, Name = "client" }.Start();
    }
}

int Run(string file, params string[] arguments)
{
    var start = new ProcessStartInfo(file) { UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true };
    foreach (var argument in arguments)
    {
        start.ArgumentList.Add(argument);
    }
    using var process = Process.Start(start)!;
    process.WaitForExit();
    return process.ExitCode;
}

void StopInstalled(string dir)
{
    Run("schtasks.exe", "/End", "/TN", TaskName);
    var own = Environment.ProcessId;
    foreach (var process in Process.GetProcessesByName(Path.GetFileNameWithoutExtension(ExeName)))
    {
        try
        {
            if (process.Id != own && process.MainModule?.FileName is { } path
                && path.StartsWith(dir, StringComparison.OrdinalIgnoreCase))
            {
                process.Kill();
                process.WaitForExit(5000);
            }
        }
        catch (Exception)
        {
            // The process exited or access was denied. The copy will report any remaining problems.
        }
        finally
        {
            process.Dispose();
        }
    }
}

int Install(string? user)
{
    if (!IsAdmin())
    {
        throw new InvalidOperationException("Setting up sensor access needs administrator rights.");
    }
    if (string.IsNullOrWhiteSpace(user))
    {
        throw new ArgumentException("Missing --user DOMAIN\\name.");
    }
    var source = AppContext.BaseDirectory;
    var target = InstalledDir();
    StopInstalled(target);
    if (!Path.GetFullPath(source).TrimEnd('\\').Equals(Path.GetFullPath(target).TrimEnd('\\'), StringComparison.OrdinalIgnoreCase))
    {
        Directory.CreateDirectory(target);
        foreach (var file in Directory.GetFiles(source, "*", SearchOption.AllDirectories))
        {
            var relative = Path.GetRelativePath(source, file);
            var destination = Path.Combine(target, relative);
            Directory.CreateDirectory(Path.GetDirectoryName(destination)!);
            File.Copy(file, destination, true);
        }
    }
    var exe = Path.Combine(target, ExeName);
    var xml = $"""
        <?xml version="1.0" encoding="UTF-16"?>
        <Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
          <RegistrationInfo><Description>Reads CPU and mainboard sensors for Lumon.</Description></RegistrationInfo>
          <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{System.Security.SecurityElement.Escape(user)}</UserId></LogonTrigger></Triggers>
          <Principals><Principal id="Author"><UserId>{System.Security.SecurityElement.Escape(user)}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
          <Settings>
            <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
            <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
            <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
            <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
            <Priority>5</Priority>
            <AllowHardTerminate>true</AllowHardTerminate>
          </Settings>
          <Actions Context="Author"><Exec><Command>"{System.Security.SecurityElement.Escape(exe)}"</Command><Arguments>--serve</Arguments></Exec></Actions>
        </Task>
        """;
    var xmlPath = Path.Combine(Path.GetTempPath(), $"monitor-app-sensors-{Environment.ProcessId}.xml");
    File.WriteAllText(xmlPath, xml, Encoding.Unicode);
    try
    {
        if (Run("schtasks.exe", "/Create", "/TN", TaskName, "/XML", xmlPath, "/F") != 0)
        {
            throw new InvalidOperationException("Could not register the scheduled task.");
        }
    }
    finally
    {
        File.Delete(xmlPath);
    }
    Run("schtasks.exe", "/Run", "/TN", TaskName);
    return 0;
}

int Uninstall()
{
    if (!IsAdmin())
    {
        throw new InvalidOperationException("Removing sensor access needs administrator rights.");
    }
    var target = InstalledDir();
    StopInstalled(target);
    Run("schtasks.exe", "/Delete", "/TN", TaskName, "/F");
    if (Directory.Exists(target)
        && !AppContext.BaseDirectory.StartsWith(target, StringComparison.OrdinalIgnoreCase))
    {
        Directory.Delete(target, true);
        var parent = Path.GetDirectoryName(target)!;
        if (Directory.Exists(parent) && !Directory.EnumerateFileSystemEntries(parent).Any())
        {
            Directory.Delete(parent);
        }
    }
    return 0;
}

int Probe(int samples, string? outPath)
{
    var report = new StringBuilder();
    void Print(string text)
    {
        Console.WriteLine(text);
        report.AppendLine(text);
    }

    Print($"admin: {IsAdmin()}");
    var watch = Stopwatch.StartNew();
    using var computer = new ComputerScope(OpenComputer());
    Print($"open_ms: {watch.ElapsedMilliseconds}");
    var update = new List<double>();
    var line = "";
    for (var sample = 0; sample < samples; sample++)
    {
        watch.Restart();
        line = Line(computer.Value);
        update.Add(watch.Elapsed.TotalMilliseconds);
        if (sample + 1 < samples)
        {
            Thread.Sleep(1000);
        }
    }
    Print($"update_ms: {string.Join(" ", update.Select(ms => ms.ToString("0.0", CultureInfo.InvariantCulture)))}");
    Print($"line: {line.Replace('\t', ' ')}");
    foreach (var hardware in All(computer.Value.Hardware))
    {
        Print($"[{hardware.HardwareType}] {hardware.Name}");
        foreach (var sensor in hardware.Sensors
                     .Where(s => s.SensorType is SensorType.Temperature or SensorType.Fan or SensorType.Control or SensorType.Power)
                     .OrderBy(s => s.SensorType).ThenBy(s => s.Index))
        {
            var value = sensor.Value is { } v ? Number(v) : "-";
            Print($"  {sensor.SensorType,-11} {sensor.Name,-28} {value}");
        }
    }
    using (var process = Process.GetCurrentProcess())
    {
        Print($"working_set_mb: {process.WorkingSet64 / (1024 * 1024)}");
        Print($"private_mb: {process.PrivateMemorySize64 / (1024 * 1024)}");
    }
    if (outPath != null)
    {
        File.WriteAllText(outPath, report.ToString());
    }
    return 0;
}

/// Close LHM even on failure to release PawnIO handles.
sealed class ComputerScope(Computer value) : IDisposable
{
    public Computer Value { get; } = value;
    public void Dispose() => Value.Close();
}
