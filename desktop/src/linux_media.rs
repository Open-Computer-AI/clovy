//! Only the main Clovy webview may ask for a microphone. Login windows and
//! external pages must never inherit an approval.
use gtk::glib::object::ObjectType;
use gtk::prelude::{Cast, DialogExt, GtkWindowExt, WidgetExt};
use tauri::{Url, WebviewWindow};
use webkit2gtk::{
    PermissionRequestExt, SettingsExt, UserMediaPermissionRequest, UserMediaPermissionRequestExt,
    WebViewExt,
};

fn trusted_page(expected: &Url, current: Option<&str>) -> bool {
    expected.scheme() == "http"
        && expected.host_str() == Some("127.0.0.1")
        && current.and_then(|s| Url::parse(s).ok()).is_some_and(|url| {
            url.origin() == expected.origin() && matches!(url.path(), "/" | "/index.html")
        })
}

fn microphone_only(audio: bool, video: bool, display: bool) -> bool {
    audio && !video && !display
}

pub fn install(window: &WebviewWindow, origin: Url) -> tauri::Result<()> {
    window.with_webview(move |webview| {
        let view = webview.inner();
        if let Some(settings) = WebViewExt::settings(&view) {
            settings.set_enable_media_stream(true);
            settings.set_enable_webrtc(true);
        }
        view.connect_permission_request(move |view, request| {
            let Some(media) = request.downcast_ref::<UserMediaPermissionRequest>() else {
                return false;
            };
            // The Rust wrapper exposes only audio and video. The WebKit 2.34+
            // display query borrows the live request for the duration of this call.
            let display = unsafe {
                webkit2gtk::ffi::webkit_user_media_permission_is_for_display_device(media.as_ptr())
                    != 0
            };
            if !microphone_only(
                media.is_for_audio_device(),
                media.is_for_video_device(),
                display,
            ) || !trusted_page(&origin, view.uri().as_deref())
            {
                request.deny();
                return true;
            }
            let parent = view
                .toplevel()
                .and_then(|w| w.downcast::<gtk::Window>().ok());
            let dialog = gtk::MessageDialog::new(
                parent.as_ref(),
                gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
                gtk::MessageType::Question,
                gtk::ButtonsType::None,
                "Allow Clovy to use your microphone?",
            );
            dialog.set_title("Microphone access");
            dialog.add_button("Cancel", gtk::ResponseType::Cancel);
            dialog.add_button("Allow", gtk::ResponseType::Accept);
            dialog.set_default_response(gtk::ResponseType::Cancel);
            let request = request.clone();
            let origin = origin.clone();
            let view = view.clone();
            dialog.connect_response(move |dialog, response| {
                if response == gtk::ResponseType::Accept
                    && trusted_page(&origin, view.uri().as_deref())
                {
                    request.allow();
                } else {
                    request.deny();
                }
                dialog.close();
            });
            dialog.show_all();
            true
        });
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_and_display_capture_never_prompt_even_with_audio() {
        assert!(microphone_only(true, false, false));
        assert!(!microphone_only(false, false, false));
        for audio in [true, false] {
            assert!(!microphone_only(audio, true, false));
            assert!(!microphone_only(audio, false, true));
            assert!(!microphone_only(audio, true, true));
        }
    }

    #[test]
    fn only_the_main_page_on_the_current_core_port_can_prompt() {
        let app = Url::parse("http://127.0.0.1:1421/").unwrap();
        assert!(trusted_page(&app, Some(app.as_str())));
        assert!(trusted_page(
            &app,
            Some("http://127.0.0.1:1421/index.html#chat")
        ));
        for uri in [
            None,
            Some("http://127.0.0.1:1422/"),
            Some("http://localhost:1421/"),
            Some("http://127.0.0.1:1421/api/"),
            Some("https://example.org/"),
            Some("about:blank"),
        ] {
            assert!(!trusted_page(&app, uri));
        }
    }
}
