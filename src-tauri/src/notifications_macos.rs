//! Notifications belong to the application bundle, never to Script Editor.
use block2::{DynBlock, RcBlock};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{Bool, ProtocolObject};
use objc2::{define_class, msg_send, ClassType};
use objc2_foundation::{
    ns_string, NSBundle, NSDictionary, NSError, NSObject, NSObjectProtocol, NSString,
};
use objc2_user_notifications::*;
use std::cell::RefCell;

thread_local! {
    // UNUserNotificationCenter holds its delegate weakly. Keep it alive for the app lifetime.
    static DELEGATE: RefCell<Option<Retained<NotificationDelegate>>> = const { RefCell::new(None) };
}

define_class!(
    #[unsafe(super = NSObject)]
    struct NotificationDelegate;
    unsafe impl NSObjectProtocol for NotificationDelegate {}
    unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &DynBlock<dyn Fn()>,
        ) {
            // Dismissing a notification must not navigate.
            if *response.actionIdentifier() == *unsafe { UNNotificationDefaultActionIdentifier } {
                let info = response.notification().request().content().userInfo();
                if let Some(value) = info.objectForKey(ns_string!("agentcrew_url")) {
                    if let Some(url) = value.downcast_ref::<NSString>() {
                        if let Some(app) = crate::events::app_handle() {
                            crate::notification_activation::open_url(&app, &url.to_string());
                        }
                    }
                }
            }
            done.call(());
        }

        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            // The existing notification mode already controls foreground delivery.
            done.call((UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound,));
        }
    }
);

fn is_app_bundle() -> bool {
    NSBundle::mainBundle().bundleIdentifier().is_some()
}

pub fn init() {
    // A bare cargo/tauri-dev executable has no notification identity. Calling the
    // native center there can raise an Objective-C exception; do not fall back to osascript.
    if !is_app_bundle() {
        return;
    }
    let delegate: Retained<NotificationDelegate> =
        unsafe { msg_send![NotificationDelegate::class(), new] };
    UNUserNotificationCenter::currentNotificationCenter()
        .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    DELEGATE.with(|slot| *slot.borrow_mut() = Some(delegate));
}

pub fn send(title: &str, body: &str, play_sound: bool, conversation_id: Option<&str>) {
    autoreleasepool(|_| {
        if !is_app_bundle() {
            eprintln!("系统通知需要运行打包后的 AgentCrew.app。");
            return;
        }
        let title = title.to_owned();
        let body = body.to_owned();
        let url = crate::notification_activation::notification_url(conversation_id);
        let authorized = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            if !granted.as_bool() {
                eprintln!("AgentCrew 通知权限未获准。");
                return;
            }
            if !error.is_null() {
                eprintln!("AgentCrew 请求通知权限失败。");
                return;
            }
            autoreleasepool(|_| {
                let content = UNMutableNotificationContent::new();
                content.setTitle(&NSString::from_str(&title));
                content.setBody(&NSString::from_str(&body));
                if play_sound {
                    content.setSound(Some(&UNNotificationSound::defaultSound()));
                }
                let value = NSString::from_str(&url);
                let info = NSDictionary::<NSString, NSString>::from_slices(
                    &[ns_string!("agentcrew_url")],
                    &[&*value],
                );
                // Erase generic types; all keys and values remain Objective-C objects.
                let info: Retained<NSDictionary> = unsafe { Retained::cast_unchecked(info) };
                // Both dictionary entries are NSStrings, valid property-list values.
                unsafe {
                    content.setUserInfo(&info);
                }
                let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
                    &NSString::from_str(&uuid::Uuid::new_v4().to_string()),
                    &content,
                    None,
                );
                let completed = RcBlock::new(|error: *mut NSError| {
                    if let Some(error) = unsafe { error.as_ref() } {
                        eprintln!("AgentCrew 发送通知失败: {}", error.localizedDescription());
                    }
                });
                UNUserNotificationCenter::currentNotificationCenter()
                    .addNotificationRequest_withCompletionHandler(&request, Some(&completed));
            });
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &authorized,
            );
    });
}
