<?php
/** Chapters and their pages stay; only what the plugin itself needed goes. */

defined( 'WP_UNINSTALL_PLUGIN' ) || exit;

global $wpdb;
$wpdb->query( "DROP TABLE IF EXISTS {$wpdb->prefix}kdx_tokens, {$wpdb->prefix}kdx_logins" ); // phpcs:ignore
delete_option( 'kdx_version' );
delete_option( 'kdx_title' );
