import { Badge } from "@/components/ui/badge";
import type { EditedMark } from "@/types/project";

/**
 * Marks a project resource the dashboard changed after the last
 * `hpy happyview deploy`. The next deploy refuses until `hpy happyview sync`
 * brings the change into the project, or the deploy is forced.
 */
export function EditedSinceDeploy({ mark }: { mark: EditedMark | null }) {
  if (!mark) return null;
  return (
    <Badge
      variant="secondary"
      title={`${mark.by}, ${new Date(mark.at).toLocaleString()}`}
    >
      Edited since deploy
    </Badge>
  );
}
