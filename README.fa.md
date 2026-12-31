<div dir="rtl" lang="fa">

# اتصال اینترنت گوشی اندروید به مک با کابل USB

با این برنامه، اینترنت گوشی اندروید را با کابل USB روی مک می‌آورید (تترینگ USB). رایگان و متن‌باز است، افزونهٔ کرنل نصب نمی‌کند و روی macOS 11 و بالاتر، در مک‌های اپل سیلیکون و اینتل کار می‌کند.

[وب‌سایت فارسی](https://frosty-universe.github.io/usb-android-tethering/fa/) · [راهنمای کامل انگلیسی](README.md)

[![صفحهٔ اصلی فارسی: دستور نصب و گوشی متصل به مک](docs/screenshots/home-fa.png)](https://frosty-universe.github.io/usb-android-tethering/fa/)

> **نسخهٔ 0.3.0 هنوز با گوشی واقعی آزمایش نشده است.** نسخه‌های قبلی با یک گوشی سامسونگ و پروتکل RNDIS آزمایش شده‌اند.

## نصب

به کابلی با قابلیت انتقال داده و [Homebrew](https://brew.sh) نیاز دارید. هنگام نصب، مک باید به گیت‌هاب و سرورهای Homebrew دسترسی داشته باشد.

</div>

```sh
brew install frosty-universe/usb-android-tethering/usb-android-tethering
sudo usb-android-tethering install
```

<div dir="rtl" lang="fa">

اگر Homebrew ندارید، از اسکریپت استفاده کنید. به Rust نسخهٔ 1.88 یا جدیدتر و ابزار خط فرمان Xcode نیاز دارد:

</div>

```sh
curl -fsSL https://raw.githubusercontent.com/frosty-universe/usb-android-tethering/main/install.sh | sh
```

<div dir="rtl" lang="fa">

در این روش، به‌جای `usb-android-tethering` همیشه مسیر کامل `/Library/PrivilegedHelperTools/usb-android-tethering` را بنویسید.

## اتصال

1. گوشی را با کابل به مک وصل کنید.
2. در تنظیمات گوشی «اشتراک‌گذاری اینترنت با USB» یا USB tethering را جستجو و روشن کنید.
3. دستور `usb-android-tethering status` را اجرا کنید. خطی با `Tether: online` یعنی وصل هستید.

**مراقب حجم بسته باشید:** گوشی بر وای‌فای اولویت دارد و مک از بستهٔ اینترنت گوشی مصرف می‌کند. اگر می‌خواهید گوشی فقط وقتی شبکهٔ دیگری ندارید استفاده شود، با `sudo usb-android-tethering install --no-primary` نصب کنید.

## رفع مشکل

| مشکل | راه‌حل |
|---|---|
| دانلود یا نصب خطا می‌دهد | دسترسی مک به گیت‌هاب و Homebrew را بررسی کنید و دستور را دوباره اجرا کنید. |
| خطای `command not found` | اگر با اسکریپت نصب کرده‌اید، مسیر کامل را بنویسید. |
| گوشی پیدا نمی‌شود | تترینگ را خاموش و روشن کنید. کابل و درگاه دیگری را امتحان کنید. |
| روی `connecting` می‌ماند | اینترنت همراه گوشی را بررسی کنید. تترینگ را خاموش و روشن کنید. |
| وصل است، ولی اینترنت ندارد | حجم باقی‌ماندهٔ بسته را بررسی کنید. اگر VPN از قبل روشن بوده، قطع و وصلش کنید. |
| خطای `Access denied` در گزارش | درایور دیگری مثل HoRNDIS قدیمی را حذف کنید و گوشی را دوباره وصل کنید. |

هنوز مشکل دارید؟ خروجی `usb-android-tethering diagnose` را بخوانید و در [گزارش مشکل](https://github.com/frosty-universe/usb-android-tethering/issues/new/choose) بفرستید.

## به‌روزرسانی و حذف

برای به‌روزرسانی، `brew upgrade` و بعد دوباره `sudo usb-android-tethering install` را اجرا کنید. اگر با اسکریپت نصب کرده‌اید، همان اسکریپت را دوباره اجرا کنید.

برای حذف کامل، این دستور را اجرا کنید. اگر با Homebrew نصب کرده‌اید، بعد از آن `brew uninstall usb-android-tethering` را هم اجرا کنید:

</div>

```sh
sudo usb-android-tethering uninstall --purge
```

<div dir="rtl" lang="fa">

## امنیت و مجوز

سرویس برای مدیریت شبکه با دسترسی root اجرا می‌شود و هیچ پورت شبکه‌ای باز نمی‌کند. پیش از نصب، [SECURITY.md](SECURITY.md) (انگلیسی) را بخوانید. مجوز برنامه [Apache-2.0](LICENSE-APACHE) یا [MIT](LICENSE-MIT) است.

</div>
