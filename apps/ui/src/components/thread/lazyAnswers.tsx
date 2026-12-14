import { type ComponentProps, lazy, Suspense } from "react";

/*
 * A question's fields and a plan's body load with the first card that asks
 * one, not at startup (ADR-114): most approvals are commands and edits.
 */

const LazyQuestionFields = lazy(() =>
  import("./ApprovalAnswer").then((module) => ({ default: module.QuestionFields })),
);
const LazyPlanBody = lazy(() =>
  import("./ApprovalAnswer").then((module) => ({ default: module.PlanBody })),
);
const LazyPlanFeedback = lazy(() =>
  import("./ApprovalAnswer").then((module) => ({ default: module.PlanFeedback })),
);

export function QuestionFields(props: ComponentProps<typeof LazyQuestionFields>) {
  return (
    <Suspense fallback={null}>
      <LazyQuestionFields {...props} />
    </Suspense>
  );
}

export function PlanBody(props: ComponentProps<typeof LazyPlanBody>) {
  return (
    <Suspense fallback={null}>
      <LazyPlanBody {...props} />
    </Suspense>
  );
}

export function PlanFeedback(props: ComponentProps<typeof LazyPlanFeedback>) {
  return (
    <Suspense fallback={null}>
      <LazyPlanFeedback {...props} />
    </Suspense>
  );
}
