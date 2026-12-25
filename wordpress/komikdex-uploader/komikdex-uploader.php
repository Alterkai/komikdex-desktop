<?php
/**
 * Plugin Name: KomikDex Uploader
 * Description: Unggah chapter ke situs ini dari aplikasi KomikDex Desktop. Untuk tema manga Themesia (MangaReader, MangaStream).
 * Version: 1.0.0
 * Requires at least: 5.6
 * Requires PHP: 7.4
 * Author: KomikDex
 * License: GPL-2.0-or-later
 */

defined( 'ABSPATH' ) || exit;

define( 'KDX_VERSION', '1.0.0' );
define( 'KDX_FILE', __FILE__ );

require __DIR__ . '/includes/auth.php';
require __DIR__ . '/includes/files.php';
require __DIR__ . '/includes/chapters.php';
require __DIR__ . '/includes/library.php';
require __DIR__ . '/includes/api.php';
require __DIR__ . '/includes/admin.php';

register_activation_hook( __FILE__, 'kdx_install' );
register_deactivation_hook( __FILE__, 'kdx_deactivate' );

function kdx_install() {
	kdx_create_tables();
	if ( ! wp_next_scheduled( 'kdx_daily' ) ) {
		wp_schedule_event( time() + HOUR_IN_SECONDS, 'daily', 'kdx_daily' );
	}
	update_option( 'kdx_version', KDX_VERSION );
}

function kdx_deactivate() {
	wp_clear_scheduled_hook( 'kdx_daily' );
}

// An update through wp-admin does not run the activation hook.
add_action(
	'plugins_loaded',
	function () {
		if ( get_option( 'kdx_version' ) !== KDX_VERSION ) {
			kdx_install();
		}
	}
);
add_action( 'kdx_daily', 'kdx_forget_expired_logins' );
add_action( 'kdx_daily', 'kdx_sweep_staging' );
