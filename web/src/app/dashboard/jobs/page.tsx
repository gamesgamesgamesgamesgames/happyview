"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { useSearchParams } from "next/navigation";
import { toast } from "sonner";
import {
  CheckCircle2,
  ChevronDown,
  Circle,
  Loader2,
  PauseCircle,
  XCircle,
} from "lucide-react";

import { useCurrentUser } from "@/hooks/use-current-user";
import { toastError } from "@/lib/format";
import {
  cancelJob,
  deleteJobSchedule,
  getJob,
  getJobLogs,
  getJobSchedules,
  getJobs,
  pauseJob,
  pauseJobSchedule,
  resumeJob,
  resumeJobSchedule,
} from "@/lib/api";
import type { Job, JobLog, JobSchedule } from "@/types/jobs";
import { SiteHeader } from "@/components/site-header";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  Sheet,
  SheetContent,
  SheetFooter,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";

const STATUS_OPTIONS = [
  { value: "all", label: "All statuses" },
  { value: "pending", label: "Pending" },
  { value: "running", label: "Running" },
  { value: "paused", label: "Paused" },
  { value: "completed", label: "Completed" },
  { value: "failed", label: "Failed" },
  { value: "cancelled", label: "Cancelled" },
  { value: "scheduled", label: "Scheduled" },
] as const;

// "Scheduled" lists the recurring schedules rather than jobs.
const SCHEDULED = "scheduled";

const sourceLabel: Record<JobSchedule["source"], string> = {
  admin: "admin",
  project: "happyview.toml",
  cache: "XRPC cache",
};

function statusBadge(status: string) {
  switch (status) {
    case "completed":
      return (
        <Badge className="bg-emerald-500/15 text-emerald-700 dark:text-emerald-400 hover:bg-emerald-500/25 border-emerald-500/20">
          completed
        </Badge>
      );
    case "failed":
      return <Badge variant="destructive">failed</Badge>;
    case "cancelled":
      return (
        <Badge className="bg-amber-500/15 text-amber-700 dark:text-amber-400 hover:bg-amber-500/25 border-amber-500/20">
          cancelled
        </Badge>
      );
    case "cancelling":
      return (
        <Badge className="bg-amber-500/15 text-amber-700 dark:text-amber-400 hover:bg-amber-500/25 border-amber-500/20">
          cancelling
        </Badge>
      );
    case "pausing":
      return (
        <Badge className="bg-gray-500/15 text-gray-700 dark:text-gray-400 hover:bg-gray-500/25 border-gray-500/20">
          pausing
        </Badge>
      );
    case "paused":
      return (
        <Badge className="bg-gray-500/15 text-gray-700 dark:text-gray-400 hover:bg-gray-500/25 border-gray-500/20">
          paused
        </Badge>
      );
    case "running":
      return (
        <Badge className="bg-blue-500/15 text-blue-700 dark:text-blue-400 hover:bg-blue-500/25 border-blue-500/20">
          running
        </Badge>
      );
    case "pending":
      return <Badge variant="secondary">pending</Badge>;
    default:
      return <Badge variant="secondary">{status}</Badge>;
  }
}

function statusIcon(status: string) {
  switch (status) {
    case "completed":
      return <CheckCircle2 className="size-4 text-emerald-500" />;
    case "failed":
      return <XCircle className="size-4 text-destructive" />;
    case "cancelled":
      return <XCircle className="size-4 text-amber-500" />;
    case "cancelling":
      return <Loader2 className="size-4 animate-spin text-amber-500" />;
    case "pausing":
      return <Loader2 className="size-4 animate-spin text-gray-500" />;
    case "paused":
      return <PauseCircle className="size-4 text-gray-500" />;
    case "running":
      return <Loader2 className="size-4 animate-spin text-blue-500" />;
    default:
      return <Circle className="size-4 text-muted-foreground" />;
  }
}

function cadence(schedule: JobSchedule): string {
  if (schedule.cron) return schedule.cron;
  const secs = schedule.interval_secs ?? 0;
  if (secs % 86400 === 0) return `every ${secs / 86400}d`;
  if (secs % 3600 === 0) return `every ${secs / 3600}h`;
  if (secs % 60 === 0) return `every ${secs / 60}m`;
  return `every ${secs}s`;
}

function hasContent(value: unknown): boolean {
  if (value == null) return false;
  if (typeof value === "object") {
    return Array.isArray(value)
      ? value.length > 0
      : Object.keys(value as Record<string, unknown>).length > 0;
  }
  return true;
}

function relativeTime(dateStr: string): string {
  const now = Date.now();
  const then = new Date(dateStr).getTime();
  const diff = now - then;
  const seconds = Math.floor(diff / 1000);
  if (seconds < 60) return "just now";
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.floor(hours / 24);
  return `${days}d ago`;
}

export default function JobsPage() {
  const { hasPermission } = useCurrentUser();
  const searchParams = useSearchParams();
  const [{ loadedFilter, jobs }, setJobsState] = useState<{
    loadedFilter: string | undefined;
    jobs: Job[];
  }>({ loadedFilter: undefined, jobs: [] });
  const [statusFilter, setStatusFilter] = useState("all");
  const [selectedJobId, setSelectedJobId] = useState<string | null>(null);
  // Holds a job opened via the `?job=` deep link that may not be present in
  // the current (filtered/paginated) `jobs` list — fetched directly by id
  // rather than relying on it showing up in the list.
  const [linkedJob, setLinkedJob] = useState<Job | null>(null);
  const appliedDeepLink = useRef(false);
  const [schedules, setSchedules] = useState<JobSchedule[] | null>(null);
  const [selectedScheduleId, setSelectedScheduleId] = useState<string | null>(
    null,
  );
  const showSchedules = statusFilter === SCHEDULED;
  const loading = showSchedules
    ? schedules === null
    : loadedFilter !== statusFilter;

  const loadSchedules = useCallback(() => {
    getJobSchedules()
      .then((resp) => setSchedules(resp.schedules))
      .catch((e) => {
        toastError("Failed to load schedules", e);
        setSchedules((prev) => prev ?? []);
      });
  }, []);

  const load = useCallback(() => {
    if (statusFilter === SCHEDULED) {
      loadSchedules();
      return;
    }
    const params = statusFilter !== "all" ? { status: statusFilter } : {};
    getJobs(params)
      .then((resp) => {
        setJobsState({ loadedFilter: statusFilter, jobs: resp.jobs });
      })
      .catch((e) => {
        toastError("Failed to load jobs", e);
        setJobsState((prev) => ({
          loadedFilter: statusFilter,
          jobs: prev.jobs,
        }));
      });
  }, [statusFilter, loadSchedules]);

  useEffect(() => {
    load();
  }, [load]);

  // Poll every 5 seconds for active jobs
  const hasActiveJobs = jobs.some(
    (j) =>
      j.status === "running" ||
      j.status === "pending" ||
      j.status === "cancelling" ||
      j.status === "pausing",
  );

  useEffect(() => {
    const interval = setInterval(load, hasActiveJobs ? 3000 : 10000);
    return () => clearInterval(interval);
  }, [load, hasActiveJobs]);

  // Open a job's detail sheet from a `?job=<id>` deep link (e.g. the "View
  // job" toast after enqueueing a collection delete). Fetched directly by id
  // rather than found in `jobs`, since the linked job may not be on the
  // current page or may not match the default status filter.
  useEffect(() => {
    if (appliedDeepLink.current) return;
    const jobParam = searchParams.get("job");
    if (!jobParam) return;
    appliedDeepLink.current = true;
    getJob(jobParam)
      .then((job) => {
        setLinkedJob(job);
        setSelectedJobId(job.id);
      })
      .catch((e) => {
        toastError("Failed to open linked job", e);
      });
  }, [searchParams]);

  const selectedJob =
    jobs.find((j) => j.id === selectedJobId) ??
    (linkedJob?.id === selectedJobId ? linkedJob : null);
  const canManage = hasPermission("jobs:manage");
  const selectedSchedule =
    schedules?.find((s) => s.id === selectedScheduleId) ?? null;

  return (
    <>
      <SiteHeader title="Jobs" />
      <div className="flex flex-1 flex-col gap-4 p-4 md:p-6">
        <div className="flex items-center justify-between">
          <h2 className="text-lg font-semibold">Background Jobs</h2>
          <Select value={statusFilter} onValueChange={setStatusFilter}>
            <SelectTrigger className="w-[160px]">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {STATUS_OPTIONS.map((opt) => (
                <SelectItem key={opt.value} value={opt.value}>
                  {opt.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>

        {showSchedules ? (
          <SchedulesTable
            schedules={schedules ?? []}
            loading={loading}
            onSelect={setSelectedScheduleId}
          />
        ) : (
          <div className="rounded-lg border">
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead className="w-[40px]" />
                  <TableHead>Type</TableHead>
                  <TableHead>Status</TableHead>
                  <TableHead>Created by</TableHead>
                  <TableHead>Created</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {loading && jobs.length === 0 && (
                  <TableRow>
                    <TableCell
                      colSpan={5}
                      className="text-muted-foreground text-center py-8"
                    >
                      <Loader2 className="size-4 animate-spin mx-auto" />
                    </TableCell>
                  </TableRow>
                )}
                {!loading && jobs.length === 0 && (
                  <TableRow>
                    <TableCell
                      colSpan={5}
                      className="text-muted-foreground text-center py-8"
                    >
                      {statusFilter !== "all"
                        ? `No ${statusFilter} jobs.`
                        : "No background jobs yet. Jobs are created by Lua scripts via jobs.create()."}
                    </TableCell>
                  </TableRow>
                )}
                {jobs.map((job) => (
                  <TableRow
                    key={job.id}
                    className="cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                    tabIndex={0}
                    role="button"
                    onClick={() => setSelectedJobId(job.id)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" || e.key === " ") {
                        e.preventDefault();
                        setSelectedJobId(job.id);
                      }
                    }}
                  >
                    <TableCell className="pr-0">
                      {statusIcon(job.status)}
                    </TableCell>
                    <TableCell className="font-mono text-sm">
                      {job.job_type}
                    </TableCell>
                    <TableCell>{statusBadge(job.status)}</TableCell>
                    <TableCell
                      className="font-mono text-xs max-w-[200px] truncate"
                      title={job.created_by}
                    >
                      {job.created_by}
                    </TableCell>
                    <TableCell
                      className="text-muted-foreground text-sm"
                      title={new Date(job.created_at).toLocaleString()}
                    >
                      {relativeTime(job.created_at)}
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </div>
        )}

        <Sheet
          open={selectedSchedule != null}
          onOpenChange={(open) => {
            if (!open) {
              setSelectedScheduleId(null);
              loadSchedules();
            }
          }}
        >
          <SheetContent className="sm:max-w-xl overflow-hidden flex flex-col">
            {selectedSchedule && (
              <ScheduleDetail
                schedule={selectedSchedule}
                canManage={canManage}
                onChanged={loadSchedules}
                onDeleted={() => {
                  setSelectedScheduleId(null);
                  loadSchedules();
                }}
                onOpenJob={(id) => {
                  setSelectedScheduleId(null);
                  getJob(id)
                    .then((job) => {
                      setLinkedJob(job);
                      setSelectedJobId(job.id);
                    })
                    .catch((e) => toastError("Failed to open job", e));
                }}
              />
            )}
          </SheetContent>
        </Sheet>

        <Sheet
          open={selectedJob != null}
          onOpenChange={(open) => {
            if (!open) {
              setSelectedJobId(null);
              setLinkedJob(null);
              load();
            }
          }}
        >
          <SheetContent className="sm:max-w-xl overflow-hidden flex flex-col">
            {selectedJob && (
              <JobDetail
                job={selectedJob}
                canManage={canManage}
                onAction={load}
              />
            )}
          </SheetContent>
        </Sheet>
      </div>
    </>
  );
}

function JobDetail({
  job,
  canManage,
  onAction,
}: {
  job: Job;
  canManage: boolean;
  onAction: () => void;
}) {
  const [actionLoading, setActionLoading] = useState<string | null>(null);
  const isActive =
    job.status === "running" ||
    job.status === "cancelling" ||
    job.status === "pausing";

  async function handleCancel() {
    setActionLoading("cancel");
    try {
      await cancelJob(job.id);
      toast.success("Job cancelled");
      onAction();
    } catch (e) {
      toastError("Failed to cancel job", e);
    } finally {
      setActionLoading(null);
    }
  }

  async function handlePause() {
    setActionLoading("pause");
    try {
      await pauseJob(job.id);
      toast.success("Job paused");
      onAction();
    } catch (e) {
      toastError("Failed to pause job", e);
    } finally {
      setActionLoading(null);
    }
  }

  async function handleResume() {
    setActionLoading("resume");
    try {
      await resumeJob(job.id);
      toast.success("Job resumed");
      onAction();
    } catch (e) {
      toastError("Failed to resume job", e);
    } finally {
      setActionLoading(null);
    }
  }

  return (
    <>
      <SheetHeader>
        <SheetTitle className="flex items-center gap-2">
          <span className="font-mono text-sm">Job Details</span>
        </SheetTitle>
      </SheetHeader>
      <div className="flex-1 min-h-0 overflow-y-auto px-4 flex flex-col gap-4">
        <div className="grid grid-cols-2 gap-4 text-sm">
          <div className="col-span-2">
            <span className="text-muted-foreground">Job ID</span>
            <p className="font-mono text-xs break-all">{job.id}</p>
          </div>
          <div>
            <span className="text-muted-foreground">Type</span>
            <p className="font-mono text-xs">{job.job_type}</p>
          </div>
          <div>
            <span className="text-muted-foreground">Status</span>
            <div className="mt-0.5">{statusBadge(job.status)}</div>
          </div>
          <div>
            <span className="text-muted-foreground">Created by</span>
            <p className="font-mono text-xs break-all">{job.created_by}</p>
          </div>
          <div>
            <span className="text-muted-foreground">Created</span>
            <p className="text-xs">
              {new Date(job.created_at).toLocaleString()}
            </p>
          </div>
          {job.started_at && (
            <div>
              <span className="text-muted-foreground">Started</span>
              <p className="text-xs">
                {new Date(job.started_at).toLocaleString()}
              </p>
            </div>
          )}
          {job.completed_at && (
            <div>
              <span className="text-muted-foreground">Completed</span>
              <p className="text-xs">
                {new Date(job.completed_at).toLocaleString()}
              </p>
            </div>
          )}
          {job.max_retries > 0 && (
            <div>
              <span className="text-muted-foreground">Retries</span>
              <p className="text-xs tabular-nums">
                {job.retries} of {job.max_retries}
              </p>
            </div>
          )}
          {job.not_before != null && job.status === "pending" && (
            <div>
              <span className="text-muted-foreground">Runs after</span>
              <p className="text-xs">
                {new Date(job.not_before).toLocaleString()}
              </p>
            </div>
          )}
          {job.schedule_id && (
            <div>
              <span className="text-muted-foreground">Schedule</span>
              <p className="font-mono text-xs break-all">{job.schedule_id}</p>
            </div>
          )}
        </div>

        {job.error && (
          <div>
            <span className="text-muted-foreground text-sm">Error</span>
            <div className="bg-destructive/10 text-destructive mt-1 rounded-md p-3 font-mono text-xs whitespace-pre-wrap">
              {job.error}
            </div>
          </div>
        )}

        <JsonSection title="Input" data={job.input} defaultOpen />
        <JsonSection
          title="Progress"
          data={job.progress}
          defaultOpen={isActive}
        />
        {hasContent(job.result) && (
          <JsonSection title="Result" data={job.result} />
        )}

        <JobLogs jobId={job.id} isActive={isActive} />
      </div>

      {canManage && (
        <SheetFooter className="border-t flex-row justify-end gap-2">
          {(job.status === "running" || job.status === "pausing") && (
            <Button
              variant="outline"
              size="sm"
              disabled={actionLoading !== null || job.status === "pausing"}
              onClick={handlePause}
            >
              {actionLoading === "pause" || job.status === "pausing"
                ? "Pausing…"
                : "Pause Job"}
            </Button>
          )}
          {job.status === "paused" && (
            <Button
              variant="default"
              size="sm"
              disabled={actionLoading !== null}
              onClick={handleResume}
            >
              {actionLoading === "resume" ? "Resuming…" : "Resume Job"}
            </Button>
          )}
          {isActive && (
            <Button
              variant="destructive"
              size="sm"
              disabled={actionLoading !== null || job.status === "cancelling"}
              onClick={handleCancel}
            >
              {job.status === "cancelling" ? "Cancelling…" : "Cancel Job"}
            </Button>
          )}
          {job.status === "paused" && (
            <Button
              variant="destructive"
              size="sm"
              disabled={actionLoading !== null}
              onClick={handleCancel}
            >
              Cancel Job
            </Button>
          )}
        </SheetFooter>
      )}
    </>
  );
}

function JobLogs({ jobId, isActive }: { jobId: string; isActive: boolean }) {
  const [logs, setLogs] = useState<JobLog[]>([]);
  const [loading, setLoading] = useState(true);
  const containerRef = useRef<HTMLDivElement>(null);

  const load = useCallback(() => {
    getJobLogs(jobId, { limit: 200 })
      .then((resp) => {
        setLogs(resp.logs);
        setLoading(false);
      })
      .catch(() => {
        setLoading(false);
      });
  }, [jobId]);

  useEffect(() => {
    load();
  }, [load]);

  useEffect(() => {
    if (!isActive) return;
    const interval = setInterval(load, 3000);
    return () => clearInterval(interval);
  }, [load, isActive]);

  useEffect(() => {
    if (containerRef.current) {
      containerRef.current.scrollTop = containerRef.current.scrollHeight;
    }
  }, [logs]);

  if (loading && logs.length === 0) {
    return (
      <div className="text-sm text-muted-foreground flex items-center gap-2">
        <Loader2 className="size-3 animate-spin" />
        Loading logs…
      </div>
    );
  }

  if (logs.length === 0) return null;

  return (
    <div>
      <span className="text-sm text-muted-foreground">Logs</span>
      <div
        ref={containerRef}
        className="mt-1 rounded-md border bg-muted/30 p-3 font-mono text-xs max-h-64 overflow-y-auto space-y-0.5"
      >
        {logs.map((log) => (
          <div key={log.id} className="flex gap-2">
            <span className="text-muted-foreground shrink-0 tabular-nums">
              {new Date(log.createdAt).toLocaleTimeString()}
            </span>
            {log.level === "warn" ? (
              <span className="text-amber-600 dark:text-amber-400 shrink-0">
                WARN
              </span>
            ) : (
              <span className="text-muted-foreground shrink-0">INFO</span>
            )}
            <span className="break-all">{log.message}</span>
          </div>
        ))}
      </div>
    </div>
  );
}

function JsonSection({
  title,
  data,
  defaultOpen = false,
}: {
  title: string;
  data: unknown;
  defaultOpen?: boolean;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const empty = !hasContent(data);

  if (empty) return null;

  return (
    <Collapsible open={open} onOpenChange={setOpen}>
      <CollapsibleTrigger asChild>
        <button
          type="button"
          className="flex w-full items-center gap-1.5 text-sm text-muted-foreground hover:text-foreground transition-colors"
        >
          <ChevronDown
            className={`size-3.5 transition-transform ${open ? "" : "-rotate-90"}`}
          />
          <span>{title}</span>
        </button>
      </CollapsibleTrigger>
      <CollapsibleContent>
        <pre className="mt-1 rounded-md border bg-muted/30 p-3 font-mono text-xs overflow-x-auto max-h-64 overflow-y-auto">
          {JSON.stringify(data, null, 2)}
        </pre>
      </CollapsibleContent>
    </Collapsible>
  );
}

function SchedulesTable({
  schedules,
  loading,
  onSelect,
}: {
  schedules: JobSchedule[];
  loading: boolean;
  onSelect: (id: string) => void;
}) {
  return (
    <div className="rounded-lg border">
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead className="w-[40px]" />
            <TableHead>Schedule</TableHead>
            <TableHead>Type</TableHead>
            <TableHead>Runs</TableHead>
            <TableHead>Next run</TableHead>
            <TableHead>Source</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {loading && schedules.length === 0 && (
            <TableRow>
              <TableCell
                colSpan={6}
                className="text-muted-foreground text-center py-8"
              >
                <Loader2 className="size-4 animate-spin mx-auto" />
              </TableCell>
            </TableRow>
          )}
          {!loading && schedules.length === 0 && (
            <TableRow>
              <TableCell
                colSpan={6}
                className="text-muted-foreground text-center py-8"
              >
                No schedules.
              </TableCell>
            </TableRow>
          )}
          {schedules.map((schedule) => (
            <TableRow
              key={schedule.id}
              className="cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              tabIndex={0}
              role="button"
              onClick={() => onSelect(schedule.id)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  onSelect(schedule.id);
                }
              }}
            >
              <TableCell className="pr-0">
                {schedule.enabled ? (
                  <Circle className="size-4 text-muted-foreground" />
                ) : (
                  <PauseCircle className="size-4 text-gray-500" />
                )}
              </TableCell>
              <TableCell className="font-mono text-sm">{schedule.id}</TableCell>
              <TableCell className="font-mono text-sm">
                {schedule.job_type}
              </TableCell>
              <TableCell className="font-mono text-xs">
                {cadence(schedule)}
              </TableCell>
              <TableCell
                className="text-muted-foreground text-sm"
                title={new Date(schedule.next_run_at).toLocaleString()}
              >
                {schedule.enabled
                  ? new Date(schedule.next_run_at).toLocaleString()
                  : statusBadge("paused")}
              </TableCell>
              <TableCell>
                <Badge variant="secondary">
                  {sourceLabel[schedule.source]}
                </Badge>
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </div>
  );
}

function ScheduleDetail({
  schedule,
  canManage,
  onChanged,
  onDeleted,
  onOpenJob,
}: {
  schedule: JobSchedule;
  canManage: boolean;
  onChanged: () => void;
  onDeleted: () => void;
  onOpenJob: (id: string) => void;
}) {
  const [actionLoading, setActionLoading] = useState<string | null>(null);

  async function run(
    action: string,
    call: () => Promise<unknown>,
    done: string,
    failed: string,
    after: () => void,
  ) {
    setActionLoading(action);
    try {
      await call();
      toast.success(done);
      after();
    } catch (e) {
      toastError(failed, e);
    } finally {
      setActionLoading(null);
    }
  }

  return (
    <>
      <SheetHeader>
        <SheetTitle className="flex items-center gap-2">
          <span className="font-mono text-sm">{schedule.id}</span>
        </SheetTitle>
      </SheetHeader>
      <div className="flex-1 min-h-0 overflow-y-auto px-4 flex flex-col gap-4">
        <div className="grid grid-cols-2 gap-4 text-sm">
          <div>
            <span className="text-muted-foreground">Type</span>
            <p className="font-mono text-xs">{schedule.job_type}</p>
          </div>
          <div>
            <span className="text-muted-foreground">Status</span>
            <div className="mt-0.5">
              {schedule.enabled ? (
                <Badge variant="secondary">active</Badge>
              ) : (
                statusBadge("paused")
              )}
            </div>
          </div>
          <div>
            <span className="text-muted-foreground">Runs</span>
            <p className="font-mono text-xs">{cadence(schedule)} (UTC)</p>
          </div>
          <div>
            <span className="text-muted-foreground">Missed runs</span>
            <p className="text-xs">
              {schedule.missed === "skip" ? "skipped" : "run once"}
            </p>
          </div>
          {schedule.enabled && (
            <div>
              <span className="text-muted-foreground">Next run</span>
              <p className="text-xs">
                {new Date(schedule.next_run_at).toLocaleString()}
              </p>
            </div>
          )}
          {schedule.last_run_at != null && (
            <div>
              <span className="text-muted-foreground">Last run</span>
              <p className="text-xs">
                {new Date(schedule.last_run_at).toLocaleString()}
              </p>
            </div>
          )}
          {schedule.max_retries > 0 && (
            <div>
              <span className="text-muted-foreground">Retries</span>
              <p className="text-xs tabular-nums">
                up to {schedule.max_retries}
                {schedule.backoff_ms != null &&
                  `, from ${schedule.backoff_ms / 1000}s`}
              </p>
            </div>
          )}
          <div>
            <span className="text-muted-foreground">Source</span>
            <p className="text-xs">
              {schedule.source === "admin"
                ? schedule.created_by
                : sourceLabel[schedule.source]}
            </p>
          </div>
        </div>

        <JsonSection title="Input" data={schedule.input} defaultOpen />
      </div>

      <SheetFooter className="border-t flex-row justify-end gap-2">
        {schedule.last_job_id && (
          <Button
            variant="outline"
            size="sm"
            onClick={() => onOpenJob(schedule.last_job_id as string)}
          >
            Last Job
          </Button>
        )}
        {canManage && schedule.enabled && (
          <Button
            variant="outline"
            size="sm"
            disabled={actionLoading !== null}
            onClick={() =>
              run(
                "pause",
                () => pauseJobSchedule(schedule.id),
                "Schedule paused",
                "Failed to pause schedule",
                onChanged,
              )
            }
          >
            {actionLoading === "pause" ? "Pausing…" : "Pause Schedule"}
          </Button>
        )}
        {canManage && !schedule.enabled && (
          <Button
            variant="default"
            size="sm"
            disabled={actionLoading !== null}
            onClick={() =>
              run(
                "resume",
                () => resumeJobSchedule(schedule.id),
                "Schedule resumed",
                "Failed to resume schedule",
                onChanged,
              )
            }
          >
            {actionLoading === "resume" ? "Resuming…" : "Resume Schedule"}
          </Button>
        )}
        {canManage && schedule.source === "admin" && (
          <AlertDialog>
            <AlertDialogTrigger asChild>
              <Button
                variant="destructive"
                size="sm"
                disabled={actionLoading !== null}
              >
                Delete Schedule
              </Button>
            </AlertDialogTrigger>
            <AlertDialogContent>
              <AlertDialogHeader>
                <AlertDialogTitle>Delete {schedule.id}?</AlertDialogTitle>
                <AlertDialogDescription>
                  No more {schedule.job_type} jobs will be queued on this
                  schedule. Jobs it already queued keep running.
                </AlertDialogDescription>
              </AlertDialogHeader>
              <AlertDialogFooter>
                <AlertDialogCancel>Cancel</AlertDialogCancel>
                <AlertDialogAction
                  variant="destructive"
                  onClick={() =>
                    run(
                      "delete",
                      () => deleteJobSchedule(schedule.id),
                      "Schedule deleted",
                      "Failed to delete schedule",
                      onDeleted,
                    )
                  }
                >
                  Delete
                </AlertDialogAction>
              </AlertDialogFooter>
            </AlertDialogContent>
          </AlertDialog>
        )}
      </SheetFooter>
    </>
  );
}
