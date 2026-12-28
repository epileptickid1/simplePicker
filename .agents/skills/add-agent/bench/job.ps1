# A Windows job: it knows everything that a program has started, also what runs on without it.
#   -Guard <process>                        when this process ends, whatever it has started ends too
#   -Measure <process,process> -Seconds 30  processor time and how many processes were started
param([int]$Guard, [string]$Measure, [int]$Skip = 5, [int]$Seconds = 30)
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class Job {
  [DllImport("kernel32")] static extern IntPtr CreateJobObjectW(IntPtr security, IntPtr name);
  [DllImport("kernel32")] static extern IntPtr OpenProcess(uint access, bool inherit, int id);
  [DllImport("kernel32")] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
  [DllImport("kernel32")] static extern bool SetInformationJobObject(IntPtr job, int kind, long[] info, int size);
  [DllImport("kernel32")] static extern bool QueryInformationJobObject(IntPtr job, int kind, long[] info, int size, IntPtr used);
  [DllImport("kernel32")] public static extern bool CloseHandle(IntPtr handle);
  public static IntPtr Of(int id, bool endTogether) {
    var job = CreateJobObjectW(IntPtr.Zero, IntPtr.Zero);
    // JOBOBJECT_EXTENDED_LIMIT_INFORMATION, the flags are the third field: KILL_ON_JOB_CLOSE.
    var limits = new long[18]; limits[2] = 0x2000;
    if (endTogether) SetInformationJobObject(job, 9, limits, 144);
    if (!AssignProcessToJobObject(job, OpenProcess(0x1F0FFF, false, id))) throw new Exception("cannot watch " + id);
    return job;
  }
  // Processor time in milliseconds, all processes that were ever in the job.
  public static double[] Used(IntPtr job) {
    var info = new long[6]; QueryInformationJobObject(job, 1, info, 48, IntPtr.Zero);
    return new double[] { (info[0] + info[1]) / 1e4, info[4] >> 32 };
  }
}
'@
if ($Guard) {
  $job = [Job]::Of($Guard, $true)
  'ready'
  Wait-Process -Id $Guard -ErrorAction SilentlyContinue
  [void][Job]::CloseHandle($job)
  exit
}
$ids = $Measure.Split(',') | ForEach-Object { [int]$_ }
$jobs = $ids | ForEach-Object { [Job]::Of($_, $false) }
Start-Sleep $Skip
$before = $jobs | ForEach-Object { , [Job]::Used($_) }
Start-Sleep $Seconds
for ($i = 0; $i -lt $ids.Count; $i++) {
  $after = [Job]::Used($jobs[$i])
  $cpu = $after[0] - $before[$i][0]
  @{ id = $ids[$i]; percent = [math]::Round($cpu / $Seconds / 10, 3); started = $after[1] - $before[$i][1]
    megabytes = [math]::Round((Get-Process -Id $ids[$i]).WorkingSet64 / 1MB, 1) } | ConvertTo-Json -Compress
}
