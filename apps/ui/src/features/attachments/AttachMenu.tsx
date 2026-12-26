import { CameraIcon, ImagesIcon } from "lucide-react";
import { type ReactNode, useRef } from "react";
import { useTranslation } from "react-i18next";

import { Menu, MenuContent, MenuItem, MenuTrigger } from "@/components/ui/menu";
import { deviceAlertsPlatform } from "@/lib/platform/push";

/**
 * Whether attaching asks for files or the camera first. Android's webview
 * opens the camera only for an input that asks for it, and otherwise shows the
 * document picker alone; iOS offers Take Photo in its own picker.
 */
export function offersCamera(): boolean {
  return deviceAlertsPlatform() === "android";
}

/** The attach button of the Android app: photos and files, or a new photo (ADR-260). */
export function AttachMenu({
  label,
  className,
  disabled,
  onFiles,
  onPhoto,
  children,
}: {
  label: string;
  className: string;
  disabled: boolean;
  /** Opens the file picker. */
  onFiles: () => void;
  onPhoto: (files: FileList | null) => void;
  /** The button's icon. */
  children: ReactNode;
}) {
  const { t } = useTranslation("composer");
  const camera = useRef<HTMLInputElement | null>(null);
  return (
    <>
      <Menu>
        <MenuTrigger className={className} disabled={disabled} aria-label={label}>
          {children}
        </MenuTrigger>
        <MenuContent side="top" align="start" aria-label={label}>
          <MenuItem icon={<ImagesIcon strokeWidth={1.5} aria-hidden />} onSelect={onFiles}>
            {t("attach.files")}
          </MenuItem>
          <MenuItem
            icon={<CameraIcon strokeWidth={1.5} aria-hidden />}
            onSelect={() => camera.current?.click()}
          >
            {t("attach.takePhoto")}
          </MenuItem>
        </MenuContent>
      </Menu>
      <input
        ref={camera}
        type="file"
        accept="image/*"
        capture="environment"
        aria-label={t("attach.takePhoto")}
        className="sr-only"
        tabIndex={-1}
        onChange={(event) => {
          onPhoto(event.target.files);
          // The same photo name can come again.
          event.target.value = "";
        }}
      />
    </>
  );
}
