// A modal dialog on the native <dialog> element: the browser makes the rest of the page inert
// (so focus stays inside) and closes it on Escape; focus then returns to what opened it.
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useEffectEvent,
  useId,
  useRef,
  useState,
  type ReactNode,
} from "react";

export function Dialog(props: {
  title: string;
  onClose: () => void;
  children: ReactNode;
  footer?: ReactNode;
  wide?: boolean;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const onCancel = useEffectEvent(() => props.onClose());

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return undefined;
    const opener = document.activeElement;
    if (!dialog.open) dialog.showModal();
    const cancel = (event: Event) => {
      event.preventDefault();
      onCancel();
    };
    dialog.addEventListener("cancel", cancel);
    return () => {
      dialog.removeEventListener("cancel", cancel);
      if (dialog.open) dialog.close();
      // React removes the element before this runs, so the browser cannot restore focus itself.
      if (opener instanceof HTMLElement && opener.isConnected) opener.focus();
    };
    // The dialog opens once, when it mounts; onCancel always calls the latest onClose.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <dialog
      ref={ref}
      className={props.wide ? "dialog dialog-wide" : "dialog"}
      aria-labelledby={titleId}
    >
      <div className="dialog-header">
        <h2 id={titleId}>{props.title}</h2>
        <button
          type="button"
          className="button button-quiet"
          onClick={props.onClose}
          aria-label="Close"
        >
          ×
        </button>
      </div>
      <div className="dialog-body">{props.children}</div>
      {props.footer && <div className="dialog-footer">{props.footer}</div>}
    </dialog>
  );
}

type OpenDialog = (render: (close: () => void) => ReactNode) => void;

const DialogContext = createContext<OpenDialog | null>(null);

/**
 * Holds the screen's open dialog, so a dialog outlives the button that opened it: an action that
 * turns Pause into Resume, or finishes the run its Cancel was for, still shows its answer. A dialog
 * is rendered from what was on screen when it opened and keeps its own form state.
 */
export function DialogHost(props: { children: ReactNode }) {
  const [render, setRender] = useState<
    ((close: () => void) => ReactNode) | null
  >(null);
  const close = useCallback(() => setRender(null), []);
  // A function in state must be wrapped, or React calls it as an updater.
  const open = useCallback<OpenDialog>((next) => setRender(() => next), []);
  return (
    <DialogContext.Provider value={open}>
      {props.children}
      {render?.(close)}
    </DialogContext.Provider>
  );
}

/** Opens a dialog in the screen's host; `render` gets the function that closes it. */
export function useDialog(): OpenDialog {
  const open = useContext(DialogContext);
  if (!open) throw new Error("useDialog is used outside DialogHost");
  return open;
}

/** A button that opens a dialog: `children` renders it, given the function that closes it. */
export function DialogButton(props: {
  label: ReactNode;
  className?: string;
  children: (close: () => void) => ReactNode;
}) {
  const open = useDialog();
  return (
    <button
      type="button"
      className={props.className ?? "button"}
      onClick={() => open(props.children)}
    >
      {props.label}
    </button>
  );
}
